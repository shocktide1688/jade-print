//! Windows sources for printers, papers, machine id, and network addresses.

pub mod addresses;
pub mod machine;
pub mod paper;
pub mod render;
pub mod print_render;
pub mod printers;
pub mod print;
pub mod spool;

pub use addresses::addresses;
pub use machine::machine_id;
pub use print::WindowsPlatform;
