//! Bruiser is an independent immediate-mode terminal UI library.
//!
//! It owns its cell buffer, drawing, style, backend and terminal lifecycle.
//! Bruiser owns its API. Compatibility with another terminal UI library is not
//! a requirement.

mod backend;
mod buffer;
mod cell;
mod crossterm;
mod event;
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
