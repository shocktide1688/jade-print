//! socket.io transport: the local server and the transit client.

pub mod client;
pub mod codec;
pub mod emitter;
pub mod handler;
pub mod events;
pub mod server;
pub mod session;

pub use client::{ClientCtx, ClientEvents, TransitConfig, TransitError};
pub use emitter::Emitter;
pub use events::{Dispatcher, LocalHandler, RenderKind, Side, TransitHandler};
pub use handler::{AuthError, EventHandler};
pub use server::{Server, ServerConfig};
pub use session::{Outbox, SessionCtx};
