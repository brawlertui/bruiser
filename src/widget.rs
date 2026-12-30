use crate::buffer::Buffer;
use crate::layout::Rect;
use crate::style::Style;

/// Immediate-mode drawing into a buffer.
pub trait Widget {
    fn render(self, area: Rect, buf: &mut Buffer);
}

/// A small text widget. Higher-level widgets belong in Brawl.
#[derive(Clone, Debug)]
pub struct Text<'a> {
    content: &'a str,
    style: Style,
}

impl<'a> Text<'a> {
    pub const fn new(content: &'a str) -> Self {
        Self {
            content,
            style: Style::new(),
        }
    }

    pub const fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }
}

impl Widget for Text<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area());
        if area.is_empty() {
            return;
        }

        for (row, line) in self.content.lines().enumerate() {
            let y = area.y.saturating_add(row as u16);
            if y >= area.bottom() {
                break;
            }
            buf.set_string_until(area.x, y, area.right(), line, self.style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Color;

    #[test]
    fn text_widget_writes_inside_its_area() {
        let mut buffer = Buffer::empty(10, 3);
        Text::new("Hello")
            .style(Style::new().fg(Color::Yellow))
            .render(Rect::new(2, 1, 6, 1), &mut buffer);
        assert_eq!(buffer.get(2, 1).unwrap().symbol(), "H");
        assert_eq!(buffer.get(6, 1).unwrap().symbol(), "o");
        assert_eq!(buffer.get(2, 1).unwrap().style().fg, Color::Yellow);
        assert_eq!(buffer.get(1, 1).unwrap().symbol(), " ");
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), " ");
    }

    #[test]
    fn text_widget_stops_at_the_area_edge() {
        let mut buffer = Buffer::empty(8, 1);
        Text::new("Hello").render(Rect::new(0, 0, 3, 1), &mut buffer);
        assert_eq!(buffer.get(0, 0).unwrap().symbol(), "H");
        assert_eq!(buffer.get(2, 0).unwrap().symbol(), "l");
        assert_eq!(buffer.get(3, 0).unwrap().symbol(), " ");
    }
}
