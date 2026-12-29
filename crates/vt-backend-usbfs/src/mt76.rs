//! Shut down the MediaTek MT76 chip inside the Xbox Wireless Adapter for Windows.
//!
//! The chip's firmware survives a USB reset: after `USBDEVFS_RESET` the MCU still runs and the
//! radio still receives for a client that is long gone. A driver that uploads its firmware into a
//! chip in that state can stall, and the Windows driver (`mt7612US.sys`) blue-screens the PC when
//! it fails to initialise its device. Only a power cycle or the vendor request used here stops it.
//!
//! The sequence is the one of the Linux `xone` driver (`xone_mt76_quiesce` and
//! `xone_mt76_reset_firmware` in `transport/mt76.c`): stop the MAC, read out what the IN endpoints
//! still hold, reset the MCU, wait until its "running" flag clears.

use std::time::Duration;

use crate::io::{Errno, UsbIo};

const TIMEOUT_MS: u32 = 1000;

const VEND_DEV_MODE: u8 = 0x01;
const VEND_MULTI_WRITE: u8 = 0x06;
const VEND_READ_CFG: u8 = 0x47;

/// `FCE_DMA_ADDR` in the configuration space; bit 0 is set while the firmware runs.
const CFG_FCE_DMA_ADDR: u16 = 0x0230;
const FIRMWARE_RUNNING: u32 = 1;
/// MAC control: bits 2 and 3 enable the transmitter and the receiver.
const REG_MAC_SYS_CTRL: u16 = 0x1004;

/// Bulk IN endpoints (WLAN packets, command responses) that may hold unread data.
pub(crate) const IN_ENDPOINTS: [u8; 2] = [4, 5];
/// Read size for draining them, a multiple of every bulk packet size.
pub(crate) const DRAIN_LEN: u32 = 0x1000;
/// An endpoint is empty when nothing came for this long.
pub(crate) const DRAIN_QUIET: Duration = Duration::from_millis(20);
/// Give up draining one endpoint after this long.
pub(crate) const DRAIN_LIMIT: Duration = Duration::from_millis(250);
/// Time the MAC needs to stop.
pub(crate) const MAC_STOP_DELAY: Duration = Duration::from_millis(20);
/// Pause between two looks at the "running" flag.
pub(crate) const POLL_DELAY: Duration = Duration::from_millis(15);
pub(crate) const POLL_RETRIES: u32 = 50;

/// Xbox Wireless Adapter for Windows, first (02e6) and second (02fe) generation.
pub(crate) fn is_xbox_adapter(vendor_id: u16, product_id: u16) -> bool {
    vendor_id == 0x045e && matches!(product_id, 0x02e6 | 0x02fe)
}

/// `true` while the firmware of an earlier user is running.
pub(crate) fn firmware_running(io: &dyn UsbIo) -> Result<bool, Errno> {
    let [lo, hi] = CFG_FCE_DMA_ADDR.to_le_bytes();
    let mut value = [0u8; 4];
    let n = io.control(
        [0xc0, VEND_READ_CFG, 0, 0, lo, hi, 4, 0],
        &mut value,
        TIMEOUT_MS,
    )?;
    if n != value.len() {
        return Err(libc::EIO);
    }
    Ok(u32::from_le_bytes(value) & FIRMWARE_RUNNING != 0)
}

/// Turn the transmitter and the receiver off.
pub(crate) fn stop_mac(io: &dyn UsbIo) -> Result<(), Errno> {
    let [lo, hi] = REG_MAC_SYS_CTRL.to_le_bytes();
    io.control(
        [0x40, VEND_MULTI_WRITE, 0, 0, lo, hi, 4, 0],
        &mut [0u8; 4],
        TIMEOUT_MS,
    )
    .map(drop)
}

/// Reset the MCU. [`firmware_running`] turns false a few milliseconds later.
pub(crate) fn reset_mcu(io: &dyn UsbIo) -> Result<(), Errno> {
    io.control([0x40, VEND_DEV_MODE, 1, 0, 0, 0, 0, 0], &mut [], TIMEOUT_MS)
        .map(drop)
}
