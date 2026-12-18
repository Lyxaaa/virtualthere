//! Simulated USB devices, so the whole stack can be exercised without hardware, kernel modules or
//! root (for example inside Docker containers).
//!
//! - [`EchoDevice`]: vendor-specific bulk loopback.
//! - [`GamepadDevice`]: an Xbox Wireless Adapter lookalike with a deterministic interrupt report
//!   stream and an echoed "rumble" channel.
//!
//! Both carry complete, valid descriptors and answer the standard control requests.

mod common;
pub mod echo;
pub mod gamepad;

pub use echo::EchoDevice;
pub use gamepad::GamepadDevice;
