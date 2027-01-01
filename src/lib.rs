//! Bruiser is an independent immediate-mode terminal UI library.
//!
//! It owns its cell buffer, drawing, style, backend and terminal lifecycle.
//! Bruiser owns its API. Compatibility with another terminal UI library is not
//! a requirement.
//!
//! The package is named `brawlertui-bruiser`. The library is `bruiser`.
//!
//! # Example
//!
//! Draw a line of text, and leave when `q` is pressed:
//!
//! ```no_run
//! use bruiser::{Event, KeyCode, Terminal, Text};
//!
//! fn main() -> std::io::Result<()> {
//!     let mut terminal = Terminal::new()?;
//!     loop {
//!         terminal.draw(|frame| {
//!             let area = frame.area();
//!             frame.render_widget(Text::new("Hello. Press q to leave."), area);
//!         })?;
//!         if let Event::Key(key) = terminal.read_event()? {
//!             if key.code == KeyCode::Char('q') {
//!                 return Ok(());
//!             }
//!         }
//!     }
//! }
//! ```
//!
//! Each frame is drawn in full, and [`Terminal`] sends only the cells that
//! changed. It restores the screen when it is dropped, and after a panic.
//! To test drawing without a real terminal, use [`Terminal::test`].

mod backend;
mod buffer;
mod cell;
mod crossterm;
mod event;
// Jab provides Bruiser's input reader on Linux; unused on other platforms.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod jab;
mod layout;
mod style;
mod terminal;
mod widget;

pub use backend::{Backend, Run, TestBackend};
pub use buffer::{Buffer, graphemes};
pub use cell::Cell;
pub use crossterm::CrosstermBackend;
pub use event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
pub use layout::{Rect, Size};
pub use style::{Color, Style};
pub use terminal::{Frame, Terminal, run};
pub use widget::{Text, Widget};
