//! In-memory [`UsbIo`] for unit tests: behaves like usbfs as far as the URB lifecycle matters.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use tokio::sync::Notify;

use crate::io::{Errno, UrbPtr, UsbIo};

#[derive(Debug, Clone)]
pub struct Submitted {
    pub ptr: usize,
    pub urb_type: u8,
    pub endpoint: u8,
    pub flags: u32,
    pub buffer_length: i32,
    /// Copy of the buffer at submit time (setup packet + OUT data for control).
    pub buffer: Vec<u8>,
}

pub struct FakeState {
    pub descriptors: Vec<u8>,
    pub speed: Result<u32, Errno>,
    pub active_config: u8,
    pub serial: Option<String>,
    pub calls: Vec<String>,
    pub pending: Vec<usize>,
    pub completed: VecDeque<usize>,
    pub submitted: Vec<Submitted>,
    pub discards: Vec<usize>,
    pub gone: bool,
    /// `"name"` or `"name:iface"` -> errno returned by that operation.
    pub fail: HashMap<String, Errno>,
    /// Firmware of the Xbox adapter's chip runs / ignores the MCU reset / requests it got.
    pub chip_running: bool,
    pub chip_stuck: bool,
    pub chip_log: Vec<&'static str>,
}

pub struct FakeIo {
    pub state: Mutex<FakeState>,
    notify: Notify,
}

impl FakeIo {
    pub fn new(descriptors: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeState {
                descriptors,
                speed: Ok(3),
                active_config: 1,
                serial: Some("SN123".into()),
                calls: Vec::new(),
                pending: Vec::new(),
                completed: VecDeque::new(),
                submitted: Vec::new(),
                discards: Vec::new(),
                gone: false,
                fail: HashMap::new(),
                chip_running: false,
                chip_stuck: false,
                chip_log: Vec::new(),
            }),
            notify: Notify::new(),
        })
    }

    pub fn fail(&self, key: &str, errno: Errno) {
        self.state
            .lock()
            .unwrap()
            .fail
            .insert(key.to_string(), errno);
    }

    pub fn calls(&self) -> Vec<String> {
        self.state.lock().unwrap().calls.clone()
    }

    pub fn clear_calls(&self) {
        self.state.lock().unwrap().calls.clear();
    }

    pub fn submitted(&self, n: usize) -> Submitted {
        self.state.lock().unwrap().submitted[n].clone()
    }

    pub fn submitted_count(&self) -> usize {
        self.state.lock().unwrap().submitted.len()
    }

    pub fn discards(&self) -> Vec<usize> {
        self.state.lock().unwrap().discards.clone()
    }

    /// The kernel completes a pending URB: fills status, actual_length and (IN) data.
    pub fn complete(&self, ptr: usize, status: i32, data: &[u8]) {
        assert!(
            self.try_complete(ptr, status, data),
            "completing a URB that is not pending"
        );
    }

    /// Like [`FakeIo::complete`] but returns `false` if the URB is not pending any more.
    pub fn try_complete(&self, ptr: usize, status: i32, data: &[u8]) -> bool {
        {
            let mut s = self.state.lock().unwrap();
            let Some(pos) = s.pending.iter().position(|p| *p == ptr) else {
                return false;
            };
            s.pending.remove(pos);
            // SAFETY: the device layer keeps the slot alive until it is reaped.
            unsafe {
                let urb = &mut *(ptr as *mut crate::sys::UsbdevfsUrb);
                let off = if urb.type_ == crate::sys::URB_TYPE_CONTROL {
                    8
                } else {
                    0
                };
                let buf = urb.buffer.cast::<u8>().add(off);
                let n = data.len().min(urb.buffer_length as usize - off);
                std::ptr::copy_nonoverlapping(data.as_ptr(), buf, n);
                urb.status = status;
                urb.actual_length = if data.is_empty() && urb.endpoint & 0x80 == 0 {
                    urb.buffer_length - off as i32
                } else {
                    n as i32
                };
            }
            s.completed.push_back(ptr);
        }
        self.notify.notify_waiters();
        self.notify.notify_one();
        true
    }

    pub fn pending(&self) -> Vec<usize> {
        self.state.lock().unwrap().pending.clone()
    }

    /// Unplug: pending URBs complete with -ESHUTDOWN, afterwards reap returns ENODEV.
    pub fn disconnect(&self) {
        let pending: Vec<usize> = self.state.lock().unwrap().pending.clone();
        for p in pending {
            self.complete(p, -108, &[]);
        }
        self.state.lock().unwrap().gone = true;
        self.notify.notify_waiters();
        self.notify.notify_one();
    }

    /// Vendor requests of the MT76 chip. Not in `calls`: those are about usbfs.
    fn chip_request(&self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, Errno> {
        let mut s = self.state.lock().unwrap();
        if s.gone {
            return Err(libc::ENODEV);
        }
        match setup {
            [0xc0, 0x47, 0, 0, 0x30, 0x02, 4, 0] => {
                data.copy_from_slice(&(0x8000_0000 | u32::from(s.chip_running)).to_le_bytes());
                Ok(4)
            }
            [0x40, 0x06, 0, 0, 0x04, 0x10, 4, 0] => {
                assert_eq!(data, [0; 4], "receiver and transmitter off");
                s.chip_log.push("stop_mac");
                Ok(4)
            }
            [0x40, 0x01, 1, 0, 0, 0, 0, 0] => {
                s.chip_log.push("reset_mcu");
                s.chip_running = s.chip_stuck;
                Ok(0)
            }
            _ => Err(libc::EPIPE),
        }
    }

    fn check(&self, name: &str, iface: Option<u8>) -> Result<(), Errno> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(match iface {
            Some(i) => format!("{name}({i})"),
            None => name.to_string(),
        });
        if s.gone {
            return Err(libc::ENODEV);
        }
        if let Some(i) = iface
            && let Some(e) = s.fail.get(&format!("{name}:{i}"))
        {
            return Err(*e);
        }
        if let Some(e) = s.fail.get(name) {
            return Err(*e);
        }
        Ok(())
    }
}

impl UsbIo for FakeIo {
    fn read_descriptors(&self) -> Result<Vec<u8>, Errno> {
        self.check("read_descriptors", None)?;
        Ok(self.state.lock().unwrap().descriptors.clone())
    }

    fn get_speed(&self) -> Result<u32, Errno> {
        self.check("get_speed", None)?;
        self.state.lock().unwrap().speed
    }

    fn capabilities(&self) -> Result<u32, Errno> {
        self.check("capabilities", None)?;
        Ok(0x1f)
    }

    fn control(&self, setup: [u8; 8], data: &mut [u8], _timeout_ms: u32) -> Result<usize, Errno> {
        if setup[0] & 0x60 == 0x40 {
            return self.chip_request(setup, data);
        }
        self.check("control", None)?;
        let s = self.state.lock().unwrap();
        match (setup[0], setup[1]) {
            (0x80, 8) => {
                data[0] = s.active_config;
                Ok(1)
            }
            (0x80, 6) if setup[3] == 3 => {
                let Some(serial) = &s.serial else {
                    return Err(libc::EPIPE);
                };
                if setup[2] == 0 {
                    data[..4].copy_from_slice(&[4, 3, 0x09, 0x04]);
                    return Ok(4);
                }
                let units: Vec<u8> = serial.encode_utf16().flat_map(u16::to_le_bytes).collect();
                data[0] = (2 + units.len()) as u8;
                data[1] = 3;
                data[2..2 + units.len()].copy_from_slice(&units);
                Ok(2 + units.len())
            }
            (0x80, 0) => {
                data[..2].copy_from_slice(&[1, 0]);
                Ok(2)
            }
            _ => Err(libc::EPIPE),
        }
    }

    fn claim_interface(&self, iface: u8) -> Result<(), Errno> {
        self.check("claim_interface", Some(iface))
    }

    fn disconnect_claim(&self, iface: u8) -> Result<(), Errno> {
        self.check("disconnect_claim", Some(iface))
    }

    fn kernel_disconnect(&self, iface: u8) -> Result<(), Errno> {
        self.check("kernel_disconnect", Some(iface))
    }

    fn kernel_connect(&self, iface: u8) -> Result<(), Errno> {
        self.check("kernel_connect", Some(iface))
    }

    fn release_interface(&self, iface: u8) -> Result<(), Errno> {
        self.check("release_interface", Some(iface))
    }

    fn set_configuration(&self, value: u8) -> Result<(), Errno> {
        self.check("set_configuration", Some(value))?;
        self.state.lock().unwrap().active_config = value;
        Ok(())
    }

    fn set_interface(&self, iface: u8, _alt: u8) -> Result<(), Errno> {
        self.check("set_interface", Some(iface))
    }

    fn clear_halt(&self, endpoint: u8) -> Result<(), Errno> {
        self.check("clear_halt", Some(endpoint))
    }

    fn reset(&self) -> Result<(), Errno> {
        self.check("reset", None)
    }

    unsafe fn submit_urb(&self, urb: UrbPtr) -> Result<(), Errno> {
        self.check("submit_urb", None)?;
        // SAFETY: valid per the trait contract.
        let u = unsafe { &*urb.0 };
        let buffer = unsafe {
            std::slice::from_raw_parts(u.buffer.cast::<u8>(), u.buffer_length.max(0) as usize)
        }
        .to_vec();
        let mut s = self.state.lock().unwrap();
        s.pending.push(urb.0 as usize);
        s.submitted.push(Submitted {
            ptr: urb.0 as usize,
            urb_type: u.type_,
            endpoint: u.endpoint,
            flags: u.flags,
            buffer_length: u.buffer_length,
            buffer,
        });
        Ok(())
    }

    unsafe fn discard_urb(&self, urb: UrbPtr) -> Result<(), Errno> {
        let p = urb.0 as usize;
        {
            let mut s = self.state.lock().unwrap();
            s.discards.push(p);
            if s.gone {
                return Err(libc::ENODEV);
            }
        }
        // The kernel kills a pending URB and completes it with -ENOENT; one that already completed
        // (or is unknown) is not on the pending list any more: EINVAL.
        if self.try_complete(p, -2, &[]) {
            Ok(())
        } else {
            Err(libc::EINVAL)
        }
    }

    fn reap_urb(&self) -> BoxFuture<'_, Result<UrbPtr, Errno>> {
        Box::pin(async move {
            loop {
                let notified = self.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                {
                    let mut s = self.state.lock().unwrap();
                    if let Some(p) = s.completed.pop_front() {
                        return Ok(UrbPtr(p as *mut _));
                    }
                    if s.gone {
                        return Err(libc::ENODEV);
                    }
                }
                notified.await;
            }
        })
    }
}
