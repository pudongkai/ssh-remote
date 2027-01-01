//! Terminal sessions on a remote Mac: the connection all front ends share,
//! the command line client, and the session window of the desktop client.

pub mod cli;
pub mod conn;
mod external;
mod keys;
mod list;
#[cfg(unix)]
mod local_tty;
mod new_claude;
mod selection;
#[cfg(unix)]
mod shell;
mod term_view;
mod ui;
pub mod window;
