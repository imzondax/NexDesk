// NexDesk, KG Tech
//! Connection model, storage and ranking. No UI or Win32 code.
mod model;
mod search;
mod storage;

pub use model::{Connection, InvalidConnection, Kind, Serial, parse_tags};
pub use search::fuzzy;
pub use storage::{Storage, StorageError};
