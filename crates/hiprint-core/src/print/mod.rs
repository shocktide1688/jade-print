//! Printing: job types, the serial queue, and the wire shapes the platform
//! layer produces.

pub mod job;
pub mod queue;
pub mod wire;

pub use job::{
    ClientType, DuplexMode, DuplexSide, JobKind, Margins, Orientation, PageSize, PdfParams,
    PdfPrintParams, PdfScale, PrintJob, PrintOutcome, PrintParams, RenderRequest, Subset,
};
pub use queue::{QueueError, SerialQueue};
pub use wire::{PaperSize, PaperSizeInfo, PrinterInfo};
