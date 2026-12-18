//! Simulated USB devices, so the whole stack can be exercised without hardware, kernel modules or
//! root (for example inside Docker containers).
//!
//! - [`EchoDevice`]: vendor-specific bulk loopback.
//! - [`GamepadDevice`]: an Xbox Wireless Adapter lookalike with a deterministic interrupt report
//!   stream and an echoed "rumble" channel.
//!
//! - [`CdcAcmDevice`]: a standards-compliant CDC-ACM serial device that loops back every byte, so
//!   the stock Linux `cdc_acm` driver creates a working `/dev/ttyACM0`.
//! - [`Xbox360Device`]: a wired Xbox 360 controller (045e:028e) that the mainline `xpad` driver
//!   binds, with a deterministic input pattern.
//!
//! All carry complete, valid descriptors and answer the standard control requests.

pub mod cdc_acm;
mod common;
pub mod echo;
pub mod gamepad;
pub mod xbox360;

pub use cdc_acm::CdcAcmDevice;
pub use echo::EchoDevice;
pub use gamepad::GamepadDevice;
pub use xbox360::Xbox360Device;
