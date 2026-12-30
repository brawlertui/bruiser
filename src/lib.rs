//! Bruiser is an independent immediate-mode terminal UI library.
//!
//! It owns its cell buffer, drawing, style, backend and terminal lifecycle.
//! Ratatui is a reference point, not a dependency. API compatibility is not a
//! requirement.

mod backend;
mod buffer;
mod cell;
mod crossterm;
mod event;
mod layout;
mod style;
mod terminal;
mod widget;

pub use backend::{Backend, TestBackend};
pub use buffer::Buffer;
pub use cell::Cell;
pub use crossterm::CrosstermBackend;
pub use event::{Event, KeyCode, KeyEvent, KeyModifiers};
pub use layout::{Rect, Size};
pub use style::{Color, Style};
pub use terminal::{Frame, Terminal, run};
pub use widget::{Text, Widget};
