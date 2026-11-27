//! SeaORM entities, one per table, plus the `object_type` enum.

pub mod event_watermark;
pub mod events;
pub mod log_chunks;
pub mod object_type;
pub mod objects;

pub use object_type::DbObjectType;
