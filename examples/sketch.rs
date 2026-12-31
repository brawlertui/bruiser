//! A small canvas for the mouse and keyboard.

use std::io;

use bruiser::{
    Buffer, Color, Event, Frame, KeyCode, MouseButton, MouseEvent, MouseEventKind, Rect, Style,
    Text,
};

const COLORS: [Color; 6] = [
    Color::BrightCyan,
    Color::BrightGreen,
    Color::BrightYellow,
    Color::BrightRed,
    Color::BrightMagenta,
    Color::BrightWhite,
];

/// Rows kept for the help and status lines.
const TOP: u16 = 1;
const BOTTOM: u16 = 1;

struct Mark {
    x: u16,
    y: u16,
    symbol: String,
    color: Color,
}

struct Sketch {
    marks: Vec<Mark>,
    cursor: (u16, u16),
    color: usize,
    mouse_capture: bool,
    /// Where the held button was last seen, to join up fast strokes.
    stroke: Option<(u16, u16)>,
    last_mouse: String,
}

fn main() -> io::Result<()> {
    bruiser::run(|terminal| {
        let mut sketch = Sketch {
            marks: Vec::new(),
            cursor: (0, TOP),
            color: 0,
            mouse_capture: true,
            stroke: None,
            last_mouse: "none yet".into(),
        };
        terminal.set_mouse_capture(true)?;
        loop {
            terminal.draw(|frame| sketch.draw(frame))?;
            let (width, height) = terminal.size();
            match terminal.read_event()? {
                Event::Key(key) => match key.code {
                    KeyCode::Esc => return Ok(()),
                    KeyCode::Char('c') if key.modifiers.ctrl => return Ok(()),
                    KeyCode::F(2) => {
                        sketch.mouse_capture = !sketch.mouse_capture;
                        sketch.stroke = None;
                        terminal.set_mouse_capture(sketch.mouse_capture)?;
                    }
                    code => sketch.key(code, width, height),
                },
                Event::Mouse(mouse) => sketch.mouse(mouse, height),
                // The next draw uses the new size.
                Event::Resize { .. } => {}
            }
        }
    })
}

impl Sketch {
    fn draw(&self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let canvas = canvas_rows(area.height);
        for mark in &self.marks {
            if canvas.contains(&mark.y) {
                let style = Style::new().fg(mark.color);
                frame
                    .buffer_mut()
                    .set_string(mark.x, mark.y, &mark.symbol, style);
            }
        }

        let help = "Drag: paint  Right: erase  Wheel/Tab: colour  Type  F2: mouse  Esc: quit";
        let line = Rect::new(0, 0, area.width, 1);
        frame.render_widget(
            Text::new(help).style(Style::new().fg(COLORS[self.color]).bold()),
            line,
        );
        if area.height > TOP {
            let (x, y) = self.cursor;
            let status = format!(
                "{}x{}  cursor {x},{y}  mouse {}  last: {}",
                area.width,
                area.height,
                if self.mouse_capture { "on" } else { "off" },
                self.last_mouse
            );
            let line = Rect::new(0, area.height - BOTTOM, area.width, 1);
            frame.render_widget(
                Text::new(&status).style(Style::new().fg(Color::BrightBlack)),
                line,
            );
        }
        if canvas.contains(&self.cursor.1) {
            frame.set_cursor(self.cursor.0, self.cursor.1);
        }
    }

    fn key(&mut self, code: KeyCode, width: u16, height: u16) {
        let (x, y) = self.cursor;
        let right = width.saturating_sub(1);
        let bottom = canvas_rows(height).end.saturating_sub(1).max(TOP);
        // A smaller window may have left the cursor outside.
        let (x, y) = (x.min(right), y.clamp(TOP, bottom));
        self.cursor = match code {
            KeyCode::Left => (x.saturating_sub(1), y),
            KeyCode::Right => ((x + 1).min(right), y),
            KeyCode::Up => (x, (y - 1).max(TOP)),
            KeyCode::Down => (x, (y + 1).min(bottom)),
            KeyCode::Home => (0, y),
            KeyCode::End => (right, y),
            KeyCode::Tab => {
                self.next_color();
                (x, y)
            }
            KeyCode::Backspace => {
                let x = x.saturating_sub(1);
                self.erase(x, y);
                (x, y)
            }
            KeyCode::Delete => {
                self.erase(x, y);
                (x, y)
            }
            KeyCode::Char(c) => {
                let symbol = c.to_string();
                let columns = columns(&symbol);
                if columns > 0 {
                    self.put(x, y, symbol);
                }
                ((x + columns).min(right), y)
            }
            _ => (x, y),
        };
    }

    fn mouse(&mut self, mouse: MouseEvent, height: u16) {
        self.last_mouse = format!("{:?} at {},{}", mouse.kind, mouse.x, mouse.y);
        let at = (mouse.x, mouse.y);
        match mouse.kind {
            MouseEventKind::Press(button) | MouseEventKind::Drag(button) => {
                let from = match mouse.kind {
                    MouseEventKind::Drag(_) => self.stroke.unwrap_or(at),
                    _ => at,
                };
                self.stroke = Some(at);
                for (x, y) in line_between(from, at) {
                    if !canvas_rows(height).contains(&y) {
                        continue;
                    }
                    self.cursor = (x, y);
                    match button {
                        MouseButton::Left => self.put(x, y, "█".into()),
                        MouseButton::Right => self.erase(x, y),
                        MouseButton::Middle => {}
                    }
                }
            }
            MouseEventKind::Release(_) => self.stroke = None,
            MouseEventKind::ScrollUp => {
                self.color = (self.color + COLORS.len() - 1) % COLORS.len();
            }
            MouseEventKind::ScrollDown => self.next_color(),
            _ => {}
        }
    }

    fn next_color(&mut self) {
        self.color = (self.color + 1) % COLORS.len();
    }

    fn put(&mut self, x: u16, y: u16, symbol: String) {
        for column in x..x + columns(&symbol) {
            self.erase(column, y);
        }
        self.marks.push(Mark {
            x,
            y,
            symbol,
            color: COLORS[self.color],
        });
    }

    /// Remove whatever covers this cell, including a wide character.
    fn erase(&mut self, x: u16, y: u16) {
        self.marks
            .retain(|mark| mark.y != y || x < mark.x || x >= mark.x + columns(&mark.symbol));
    }
}

/// The rows between the help and status lines.
fn canvas_rows(height: u16) -> std::ops::Range<u16> {
    TOP..height.saturating_sub(BOTTOM)
}

/// How many columns Bruiser gives a character: 0, 1 or 2.
fn columns(symbol: &str) -> u16 {
    let mut buffer = Buffer::empty(2, 1);
    buffer.set_string(0, 0, symbol, Style::new().bold());
    (0..2)
        .filter(|&x| buffer.get(x, 0).is_some_and(|cell| cell.style().bold))
        .count() as u16
}

/// Cells on a straight line, both ends included.
fn line_between(from: (u16, u16), to: (u16, u16)) -> impl Iterator<Item = (u16, u16)> {
    let (dx, dy) = (
        i32::from(to.0) - i32::from(from.0),
        i32::from(to.1) - i32::from(from.1),
    );
    let steps = dx.abs().max(dy.abs()).max(1);
    (0..=steps).map(move |step| {
        let x = i32::from(from.0) + dx * step / steps;
        let y = i32::from(from.1) + dy * step / steps;
        (x as u16, y as u16)
    })
}
