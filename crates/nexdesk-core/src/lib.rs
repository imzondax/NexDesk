// NexDesk, ZNDX Software
//! Connection model, storage and ranking. No UI or Win32 code.
mod model;
mod search;
mod storage;
mod transfer;

pub use model::{
    Connection, Defaults, Gateway, InvalidConnection, Kind, Login, Serial, mac_text, parse_mac,
    parse_tags,
};
pub use search::fuzzy;
pub use storage::{Storage, StorageError};
pub use transfer::{ImportError, Imported, export_csv, export_rdp, parse_file};
