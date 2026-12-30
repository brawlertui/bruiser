use std::io;

use bruiser::{Color, Event, KeyCode, Style, Terminal, Text};

fn main() -> io::Result<()> {
    let mut terminal = Terminal::new()?;
    loop {
        terminal.draw(|frame| {
            let area = frame.area();
            frame.render_widget(
                Text::new("Hello from Bruiser").style(Style::new().fg(Color::BrightCyan).bold()),
                area,
            );
            let mut line = area;
            line.y = area.y.saturating_add(2);
            line.height = 1;
            frame.render_widget(Text::new("Independent TUI core"), line);
            line.y = area.y.saturating_add(4);
            frame.render_widget(
                Text::new("Press q or Esc to exit").style(Style::new().fg(Color::Yellow)),
                line,
            );
        })?;

        if let Event::Key(key) = terminal.read_event()? {
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Char('c') if key.modifiers.ctrl => break,
                _ => {}
            }
        }
    }
    Ok(())
}
