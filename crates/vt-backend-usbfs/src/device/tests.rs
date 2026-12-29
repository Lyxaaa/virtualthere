//! URB lifecycle tests against the in-memory fake: submit, complete, discard before/after
//! completion, device gone, close, claims, configuration, reset.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::future::BoxFuture;
use vt_usb::{Direction, Speed, TransferType, UrbRequest, UrbResult, UsbDevice, status};

use super::*;
use crate::desc::testdata;
use crate::fake::FakeIo;

fn device_with(descriptors: Vec<u8>) -> (Arc<FakeIo>, UsbfsDevice) {
    let fake = FakeIo::new(descriptors);
    let io: Arc<dyn UsbIo> = fake.clone();
    let dev = UsbfsDevice::with_io(
        io,
        Params {
            busid: "1-2".into(),
            label: "Test device".into(),
            location: Location::default(),
            rebind_on_close: true,
        },
    )
    .unwrap();
    (fake, dev)
}

fn xbox() -> (Arc<FakeIo>, UsbfsDevice) {
    device_with(testdata::xbox_02fe())
}

fn bulk_in(endpoint: u8, length: u32) -> UrbRequest {
    UrbRequest {
        seqnum: 1,
        endpoint,
        direction: Direction::In,
        transfer_type: TransferType::Bulk,
        transfer_flags: 0,
        length,
        setup: [0; 8],
        data: Vec::new(),
        interval: 0,
        start_frame: 0,
        iso_packets: Vec::new(),
    }
}

fn bulk_out(endpoint: u8, data: &[u8]) -> UrbRequest {
    UrbRequest {
        direction: Direction::Out,
        length: data.len() as u32,
        data: data.to_vec(),
        ..bulk_in(endpoint, 0)
    }
}

fn control(setup: [u8; 8], data: &[u8]) -> UrbRequest {
    UrbRequest {
        endpoint: 0,
        direction: if setup[0] & 0x80 != 0 {
            Direction::In
        } else {
            Direction::Out
        },
        transfer_type: TransferType::Control,
        length: u32::from(u16::from_le_bytes([setup[6], setup[7]])),
        setup,
        data: data.to_vec(),
        ..bulk_in(0, 0)
    }
}

/// Let the reaper task and anything else runnable make progress.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

fn live(dev: &UsbfsDevice) -> usize {
    dev.live_urbs()
}

#[tokio::test(flavor = "current_thread")]
async fn info_reflects_descriptors_speed_and_serial() {
    let (_fake, dev) = xbox();
    let i = dev.info();
    assert_eq!((i.vendor_id, i.product_id), (0x045e, 0x02fe));
    assert_eq!(i.busid, "1-2");
    assert_eq!(i.speed, Speed::High);
    assert_eq!(i.configuration_value, 1);
    assert_eq!(i.num_configurations, 1);
    assert_eq!(i.interfaces.len(), 1);
    assert_eq!(
        (
            i.interfaces[0].class,
            i.interfaces[0].subclass,
            i.interfaces[0].protocol
        ),
        (0xff, 0xff, 0xff)
    );
    assert_eq!(i.label, "Test device");
    assert_eq!(dev.serial(), Some("SN123"));
    assert_eq!(
        dev.active_config_descriptor(),
        testdata::xbox_02fe()[18..].to_vec()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn speed_falls_back_to_descriptors_when_the_ioctl_fails() {
    let fake = FakeIo::new(testdata::xbox_02fe());
    fake.fail("get_speed", libc::ENOTTY);
    let io: Arc<dyn UsbIo> = fake.clone();
    let dev = UsbfsDevice::with_io(
        io,
        Params {
            busid: "x".into(),
            label: String::new(),
            location: Location::default(),
            rebind_on_close: false,
        },
    )
    .unwrap();
    assert_eq!(dev.info().speed, Speed::High);
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_bad_busids() {
    let io: Arc<dyn UsbIo> = FakeIo::new(testdata::xbox_02fe());
    for b in ["", "é", &"x".repeat(32)] {
        let r = UsbfsDevice::with_io(
            io.clone(),
            Params {
                busid: b.into(),
                label: String::new(),
                location: Location::default(),
                rebind_on_close: false,
            },
        );
        assert!(r.is_err(), "busid {b:?} must be rejected");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn bulk_in_completes_with_the_returned_bytes() {
    let (fake, dev) = xbox();
    let fut = dev.submit(bulk_in(4, 512));
    let s = fake.submitted(0);
    assert_eq!(
        (s.urb_type, s.endpoint, s.buffer_length),
        (crate::sys::URB_TYPE_BULK, 0x84, 512)
    );
    assert_eq!(live(&dev), 1);
    fake.complete(s.ptr, 0, &[1, 2, 3]);
    let r = fut.await;
    assert_eq!(r, UrbResult::input(vec![1, 2, 3]));
    settle().await;
    assert_eq!(live(&dev), 0, "slot freed after reap");
}

#[tokio::test(flavor = "current_thread")]
async fn bulk_out_reports_actual_length_and_sends_the_payload() {
    let (fake, dev) = xbox();
    let fut = dev.submit(bulk_out(8, &[9, 8, 7, 6, 5]));
    let s = fake.submitted(0);
    assert_eq!(s.endpoint, 0x08);
    assert_eq!(s.buffer, vec![9, 8, 7, 6, 5]);
    fake.complete(s.ptr, 0, &[1, 1, 1, 1, 1]);
    // The fake reports the full length for OUT when no data is read back.
    let r = fut.await;
    assert_eq!(r.status, 0);
    assert!(r.data.is_empty());
    assert_eq!(r.actual_length, 5);
}

#[tokio::test(flavor = "current_thread")]
async fn control_in_puts_setup_first_and_returns_only_the_data_stage() {
    let (fake, dev) = xbox();
    let setup = [0x80, 6, 0, 1, 0, 0, 18, 0];
    let fut = dev.submit(control(setup, &[]));
    let s = fake.submitted(0);
    assert_eq!(
        (s.urb_type, s.endpoint, s.buffer_length),
        (crate::sys::URB_TYPE_CONTROL, 0x80, 8 + 18)
    );
    assert_eq!(&s.buffer[..8], &setup);
    let desc = testdata::xbox_02fe()[..18].to_vec();
    fake.complete(s.ptr, 0, &desc);
    let r = fut.await;
    assert_eq!(r.status, 0);
    assert_eq!(r.data, desc);
}

#[tokio::test(flavor = "current_thread")]
async fn control_out_carries_the_data_stage_and_validates_length() {
    let (fake, dev) = xbox();
    let setup = [0x40, 0x01, 0, 0, 0, 0, 3, 0];
    let fut = dev.submit(control(setup, &[1, 2, 3]));
    let s = fake.submitted(0);
    assert_eq!(s.endpoint, 0);
    assert_eq!(s.buffer, [&setup[..], &[1, 2, 3][..]].concat());
    fake.complete(s.ptr, 0, &[]);
    assert_eq!(fut.await.actual_length, 3);

    // wLength says 3 but only 2 bytes were supplied: refused without touching the kernel.
    let bad = dev.submit(control(setup, &[1, 2])).await;
    assert_eq!(bad.status, status::INVALID);
    assert_eq!(fake.submitted_count(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn flags_are_translated_not_copied_and_endpoint_types_map() {
    let (fake, dev) = xbox();
    let mut req = bulk_out(8, &[1]);
    req.transfer_flags = 0x1 | 0x4 | 0x40 | 0x8000; // SHORT_NOT_OK | junk | ZERO_PACKET | junk
    let f1 = dev.submit(req);
    assert_eq!(
        fake.submitted(0).flags,
        crate::sys::URB_SHORT_NOT_OK | crate::sys::URB_ZERO_PACKET
    );
    let mut intr = bulk_in(1, 8);
    intr.transfer_type = TransferType::Interrupt;
    let f2 = dev.submit(intr);
    let s = fake.submitted(1);
    assert_eq!(
        (s.urb_type, s.endpoint, s.flags),
        (crate::sys::URB_TYPE_INTERRUPT, 0x81, 0)
    );
    drop((f1, f2));
}

#[tokio::test(flavor = "current_thread")]
async fn isochronous_and_oversized_transfers_are_refused_without_a_kernel_call() {
    let (fake, dev) = xbox();
    let mut iso = bulk_in(1, 64);
    iso.transfer_type = TransferType::Isochronous;
    assert_eq!(dev.submit(iso).await.status, status::NOT_SUPPORTED);
    let big = bulk_in(4, (MAX_URB_BYTES + 1) as u32);
    assert_eq!(dev.submit(big).await.status, status::INVALID);
    assert_eq!(fake.submitted_count(), 0);
    assert_eq!(live(&dev), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn kernel_status_values_map_to_usbip_status() {
    let (fake, dev) = xbox();
    for (kernel, expected) in [
        (-32, status::STALL),
        (-75, status::OVERFLOW),
        (-71, status::PROTOCOL),
        (-121, status::SHORT),
        (-110, status::TIMEOUT),
        (-108, status::NO_DEVICE),
        (-2, status::UNLINKED),
        (-104, status::UNLINKED),
        (7, status::IO),
    ] {
        let fut = dev.submit(bulk_in(4, 8));
        let s = fake.submitted(fake.submitted_count() - 1);
        fake.complete(s.ptr, kernel, &[]);
        assert_eq!(fut.await.status, expected, "kernel status {kernel}");
    }
    assert_eq!(map_urb_status(0), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_the_future_discards_exactly_that_urb() {
    let (fake, dev) = xbox();
    let a = dev.submit(bulk_in(4, 512));
    let b = dev.submit(bulk_in(5, 512));
    let (pa, pb) = (fake.submitted(0).ptr, fake.submitted(1).ptr);
    assert_eq!(live(&dev), 2);

    drop(a);
    assert_eq!(fake.discards(), vec![pa], "only A is discarded");
    settle().await;
    assert_eq!(
        live(&dev),
        1,
        "A's slot is freed once the kernel completed it with ENOENT"
    );

    // B is untouched and still works.
    fake.complete(pb, 0, &[42]);
    assert_eq!(b.await, UrbResult::input(vec![42]));
    settle().await;
    assert_eq!(live(&dev), 0);
    assert_eq!(fake.discards(), vec![pa]);
}

#[tokio::test(flavor = "current_thread")]
async fn discard_after_completion_before_reap_is_harmless() {
    let (fake, dev) = xbox();
    let a = dev.submit(bulk_in(4, 512));
    let pa = fake.submitted(0).ptr;
    // The kernel completes the URB, but the reaper has not run yet (current-thread runtime, no
    // await in between): the client unlinks "too late".
    fake.complete(pa, 0, &[1, 2, 3]);
    drop(a);
    assert_eq!(
        fake.discards(),
        vec![pa],
        "discard was attempted and the fake answered EINVAL"
    );
    settle().await;
    assert_eq!(
        live(&dev),
        0,
        "the completed URB is still reaped and freed, nothing leaks"
    );
    // And the next URB on a recycled address is not affected by the stale guard.
    let c = dev.submit(bulk_in(4, 512));
    let pc = fake.submitted(1).ptr;
    fake.complete(pc, 0, &[7]);
    assert_eq!(c.await, UrbResult::input(vec![7]));
    assert_eq!(fake.discards(), vec![pa]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_stale_guard_never_discards_a_recycled_address() {
    let (fake, dev) = xbox();
    let a = dev.submit(bulk_in(4, 16));
    let pa = fake.submitted(0).ptr;
    fake.complete(pa, 0, &[1]);
    let r = a.await; // result consumed, guard disarmed
    assert_eq!(r.data, vec![1]);
    settle().await;
    for _ in 0..8 {
        let n = dev.submit(bulk_in(4, 16)); // likely reuses the freed address
        let p = fake.submitted(fake.submitted_count() - 1).ptr;
        fake.complete(p, 0, &[2]);
        assert_eq!(n.await.data, vec![2]);
        settle().await;
    }
    assert!(
        fake.discards().is_empty(),
        "completed URBs are never discarded"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn urbs_on_different_endpoints_complete_independently() {
    let (fake, dev) = xbox();
    let long_in = dev.submit(bulk_in(4, 512)); // stays pending
    let out = dev.submit(bulk_out(8, &[1, 2]));
    let p_out = fake.submitted(1).ptr;
    fake.complete(p_out, 0, &[]);
    assert_eq!(
        out.await.status,
        0,
        "OUT finishes while the IN URB is still pending"
    );
    assert_eq!(live(&dev), 1);
    drop(long_in);
}

#[tokio::test(flavor = "current_thread")]
async fn device_unplug_fails_every_pending_urb_with_enodev() {
    let (fake, dev) = xbox();
    let a = dev.submit(bulk_in(4, 512));
    let b = dev.submit(bulk_in(5, 512));
    fake.disconnect();
    let (ra, rb) = tokio::join!(a, b);
    assert_eq!(ra.status, status::NO_DEVICE);
    assert_eq!(rb.status, status::NO_DEVICE);
    settle().await;
    assert!(dev.is_gone());
    assert_eq!(live(&dev), 0);
    // New submissions fail fast and never reach the kernel.
    let before = fake.submitted_count();
    assert_eq!(dev.submit(bulk_in(4, 8)).await.status, status::NO_DEVICE);
    assert_eq!(fake.submitted_count(), before);
    assert_eq!(dev.open().await, Err(status::NO_DEVICE));
}

#[tokio::test(flavor = "current_thread")]
async fn enodev_from_any_ioctl_completes_pending_urbs_with_enodev() {
    let (fake, dev) = xbox();
    let a = dev.submit(bulk_in(4, 512));
    fake.fail("set_interface", libc::ENODEV);
    assert_eq!(dev.set_interface(0, 1).await, status::NO_DEVICE);
    assert_eq!(
        a.await.status,
        status::NO_DEVICE,
        "completed immediately, before the kernel reported anything"
    );
    assert!(dev.is_gone());
    // The slot stays allocated (the kernel may still reap it) until the device is dropped.
    assert_eq!(live(&dev), 1);
    let counter = dev.shared.live.clone();
    drop(dev);
    settle().await;
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "freed when the fd is closed with the device"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn submit_ioctl_errors_become_statuses_and_free_the_slot() {
    let (fake, dev) = xbox();
    fake.fail("submit_urb", libc::EBUSY);
    assert_eq!(dev.submit(bulk_in(4, 8)).await.status, -libc::EBUSY);
    assert_eq!(live(&dev), 0);
    fake.fail("submit_urb", libc::ENODEV);
    assert_eq!(dev.submit(bulk_in(4, 8)).await.status, status::NO_DEVICE);
    assert!(dev.is_gone());
    assert_eq!(live(&dev), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_the_device_wakes_waiters_and_frees_everything() {
    let (_fake, dev) = xbox();
    let counter = dev.shared.live.clone();
    let a = dev.submit(bulk_in(4, 512));
    drop(dev);
    assert_eq!(a.await.status, status::NO_DEVICE);
    settle().await;
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn open_claims_every_interface_with_disconnect_claim() {
    let (fake, dev) = device_with(testdata::build(&[(1, &[0, 1])]));
    fake.clear_calls();
    dev.open().await.unwrap();
    assert_eq!(
        fake.calls(),
        vec!["reset", "disconnect_claim(0)", "disconnect_claim(1)"]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn claim_falls_back_to_ioctl_disconnect_then_plain_claim() {
    let (fake, dev) = xbox();
    fake.clear_calls();
    fake.fail("disconnect_claim", libc::ENOTTY);
    dev.open().await.unwrap();
    assert_eq!(
        fake.calls(),
        vec![
            "reset",
            "disconnect_claim(0)",
            "kernel_disconnect(0)",
            "claim_interface(0)"
        ]
    );

    // Both detach variants are refused: the plain claim still gets its chance.
    dev.close().await;
    fake.clear_calls();
    fake.fail("kernel_disconnect", libc::EPERM);
    dev.open().await.unwrap();
    assert_eq!(fake.calls().last().unwrap(), "claim_interface(0)");
}

#[tokio::test(flavor = "current_thread")]
async fn open_failure_returns_the_errno_and_releases_what_was_claimed() {
    let (fake, dev) = device_with(testdata::build(&[(1, &[0, 1])]));
    fake.fail("disconnect_claim:1", libc::EBUSY);
    fake.fail("claim_interface:1", libc::EBUSY);
    fake.clear_calls();
    assert_eq!(dev.open().await, Err(-libc::EBUSY));
    let calls = fake.calls();
    assert!(
        calls.contains(&"release_interface(0)".to_string()),
        "interface 0 released again: {calls:?}"
    );
    // Nothing is claimed any more: close does not try to release again.
    fake.clear_calls();
    dev.close().await;
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| c.starts_with("release_interface"))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn close_discards_and_reaps_pending_urbs_then_releases_interfaces() {
    let (fake, dev) = xbox();
    dev.open().await.unwrap();
    let a = dev.submit(bulk_in(4, 512));
    let b = dev.submit(bulk_in(5, 512));
    fake.clear_calls();
    dev.close().await;
    let mut d = fake.discards();
    d.sort_unstable();
    let mut expected = vec![fake.submitted(0).ptr, fake.submitted(1).ptr];
    expected.sort_unstable();
    assert_eq!(d, expected, "both URBs discarded");
    assert_eq!(live(&dev), 0, "and reaped/freed before close returned");
    let calls = fake.calls();
    assert_eq!(
        calls,
        vec!["reset", "release_interface(0)", "kernel_connect(0)"],
        "reset for the next client, release, then hand it back to the kernel"
    );
    assert_eq!(a.await.status, status::UNLINKED);
    assert_eq!(b.await.status, status::UNLINKED);
    // The device can be opened again by the next client.
    dev.open().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn set_configuration_releases_sets_and_reclaims_in_order() {
    let (fake, dev) = device_with(testdata::build(&[(1, &[0]), (2, &[0, 1])]));
    dev.open().await.unwrap();
    fake.clear_calls();
    assert_eq!(dev.set_configuration(2).await, 0);
    assert_eq!(
        fake.calls(),
        vec![
            "release_interface(0)",
            "set_configuration(2)",
            "disconnect_claim(0)",
            "disconnect_claim(1)"
        ]
    );
    let i = dev.info();
    assert_eq!(i.configuration_value, 2);
    assert_eq!(i.interfaces.len(), 2);
    assert_eq!(dev.active_config_descriptor()[5], 2);
}

#[tokio::test(flavor = "current_thread")]
async fn set_configuration_to_the_active_value_touches_nothing() {
    // usbip-win2 re-sends SET_CONFIGURATION(1) for an already configured device.
    let (fake, dev) = device_with(testdata::build(&[(1, &[0]), (2, &[0, 1])]));
    dev.open().await.unwrap();
    fake.clear_calls();
    assert_eq!(dev.set_configuration(1).await, status::OK);
    assert!(fake.calls().is_empty(), "no ioctl: {:?}", fake.calls());
    assert_eq!(dev.info().configuration_value, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn set_configuration_errors_are_reported_and_state_is_kept() {
    let (fake, dev) = device_with(testdata::build(&[(1, &[0]), (2, &[0, 1])]));
    dev.open().await.unwrap();
    assert_eq!(
        dev.set_configuration(9).await,
        status::INVALID,
        "unknown configuration"
    );
    fake.fail("set_configuration", libc::EBUSY);
    fake.clear_calls();
    assert_eq!(dev.set_configuration(2).await, -libc::EBUSY);
    assert_eq!(dev.info().configuration_value, 1);
    assert!(
        fake.calls().contains(&"disconnect_claim(0)".to_string()),
        "old claims restored"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn set_interface_and_clear_halt_pass_through_and_report_errors() {
    let (fake, dev) = xbox();
    assert_eq!(dev.set_interface(0, 1).await, 0);
    assert_eq!(dev.clear_halt(0x84).await, 0);
    assert!(fake.calls().contains(&"set_interface(0)".to_string()));
    assert!(fake.calls().contains(&"clear_halt(132)".to_string()));
    fake.fail("clear_halt", libc::EPIPE);
    assert_eq!(dev.clear_halt(0x84).await, status::STALL);
    fake.fail("set_interface", libc::EINVAL);
    assert_eq!(dev.set_interface(0, 9).await, status::INVALID);
}

#[tokio::test(flavor = "current_thread")]
async fn reset_reclaims_interfaces_and_never_reports_success_on_failure() {
    let (fake, dev) = xbox();
    dev.open().await.unwrap();
    fake.clear_calls();
    assert_eq!(dev.reset().await, 0);
    assert_eq!(fake.calls(), vec!["reset", "disconnect_claim(0)"]);

    fake.fail("reset", libc::EBUSY);
    assert_eq!(dev.reset().await, -libc::EBUSY);

    // A reset that makes the device re-enumerate surfaces as ENODEV: the device is gone.
    fake.fail("reset", libc::ENODEV);
    let a = dev.submit(bulk_in(4, 8));
    assert_eq!(dev.reset().await, status::NO_DEVICE);
    assert_eq!(a.await.status, status::NO_DEVICE);
    assert!(dev.is_gone());
}

#[tokio::test(flavor = "current_thread")]
async fn every_session_starts_on_a_freshly_reset_device() {
    let (fake, dev) = xbox();
    let resets = || fake.calls().iter().filter(|c| *c == "reset").count();
    // Unknown state after the export was created: reset before the first client.
    dev.open().await.unwrap();
    assert_eq!(resets(), 1);
    // The session ends (cleanly or not): reset at once, so the next import does not wait for it.
    dev.close().await;
    assert_eq!(resets(), 2);
    dev.open().await.unwrap();
    assert_eq!(resets(), 2, "already fresh, not reset twice");
    dev.close().await;
    assert_eq!(resets(), 3);
}

#[tokio::test(flavor = "current_thread")]
async fn close_without_a_session_does_not_reset() {
    let (fake, dev) = xbox();
    fake.clear_calls();
    dev.close().await; // unshared before any client attached
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    dev.open().await.unwrap();
    dev.close().await;
    fake.clear_calls();
    dev.close().await; // the engine closes again when the export is removed
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_reset_does_not_block_sharing_and_is_retried() {
    let (fake, dev) = xbox();
    fake.fail("reset", libc::EPERM);
    dev.open().await.unwrap();
    dev.close().await;
    fake.state.lock().unwrap().fail.remove("reset");
    fake.clear_calls();
    dev.open().await.unwrap();
    assert_eq!(fake.calls(), vec!["reset", "disconnect_claim(0)"]);
}

#[tokio::test(flavor = "current_thread")]
async fn re_enumeration_on_the_session_reset_ends_the_export() {
    let (fake, dev) = xbox();
    dev.open().await.unwrap();
    fake.fail("reset", libc::ENODEV);
    dev.close().await;
    assert!(dev.is_gone());
    assert_eq!(dev.open().await, Err(status::NO_DEVICE));

    let (fake, dev) = xbox();
    fake.fail("reset", libc::ENODEV);
    assert_eq!(dev.open().await, Err(status::NO_DEVICE));
    assert!(dev.is_gone());
}

#[tokio::test(flavor = "current_thread")]
async fn running_adapter_firmware_is_stopped_around_every_session() {
    let (fake, dev) = xbox();
    fake.state.lock().unwrap().chip_running = true;
    dev.open().await.unwrap();
    {
        let mut s = fake.state.lock().unwrap();
        assert_eq!(s.chip_log, ["stop_mac", "reset_mcu"]);
        assert!(!s.chip_running);
        // Both bulk IN endpoints were read out in between, and nothing is left behind.
        let read: Vec<u8> = s.submitted.iter().map(|u| u.endpoint).collect();
        assert_eq!(read, [0x84, 0x85]);
        assert!(s.pending.is_empty());
        s.chip_log.clear();
        s.chip_running = true; // the client's driver starts its own firmware
    }
    dev.close().await;
    assert_eq!(
        fake.state.lock().unwrap().chip_log,
        ["stop_mac", "reset_mcu"],
        "stopped when the session ends"
    );
    fake.state.lock().unwrap().chip_log.clear();
    dev.open().await.unwrap();
    assert!(
        fake.state.lock().unwrap().chip_log.is_empty(),
        "an idle adapter is left alone"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn an_adapter_that_does_not_stop_is_never_handed_out() {
    let (fake, dev) = xbox();
    {
        let mut s = fake.state.lock().unwrap();
        s.chip_running = true;
        s.chip_stuck = true;
    }
    fake.clear_calls();
    assert_eq!(dev.open().await, Err(-libc::ETIMEDOUT));
    assert!(fake.calls().contains(&"release_interface(0)".to_string()));
    // It works again once the adapter has recovered.
    fake.state.lock().unwrap().chip_stuck = false;
    dev.open().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn other_devices_never_get_the_adapter_requests() {
    let mut other = testdata::xbox_02fe();
    other[8] = 0x34; // idVendor
    let (fake, dev) = device_with(other);
    fake.state.lock().unwrap().chip_running = true;
    dev.open().await.unwrap();
    dev.close().await;
    let s = fake.state.lock().unwrap();
    assert!(s.chip_log.is_empty() && s.chip_running);
}

#[test]
fn claim_one_surfaces_enodev_immediately() {
    let fake = FakeIo::new(testdata::xbox_02fe());
    fake.fail("disconnect_claim", libc::ENODEV);
    assert_eq!(claim_one(&*fake, 0), Err(libc::ENODEV));
    assert_eq!(fake.calls(), vec!["disconnect_claim(0)"]);
}

/// A boxed `submit` future must not borrow the device (engine spawns it).
#[tokio::test(flavor = "current_thread")]
async fn submit_future_is_static_and_send() {
    fn assert_static<T: Send + 'static>(_: &T) {}
    let (fake, dev) = xbox();
    let fut: BoxFuture<'static, UrbResult> = dev.submit(bulk_in(4, 8));
    assert_static(&fut);
    let handle = tokio::spawn(fut);
    let p = fake.submitted(0).ptr;
    fake.complete(p, 0, &[5]);
    assert_eq!(handle.await.unwrap().data, vec![5]);
}

#[test]
fn kernel_status_mapping_is_total() {
    for s in -200..200 {
        let m = map_urb_status(s);
        assert!(m <= 0, "status {s} mapped to positive {m}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn discard_with_a_wrong_id_is_ignored() {
    // Models a stale guard whose URB was freed and whose address got reused by a newer URB.
    let (fake, dev) = xbox();
    let a = dev.submit(bulk_in(4, 8));
    let (key, id) = {
        let inner = dev.shared.lock();
        let (k, p) = inner.pending.iter().next().unwrap();
        (*k, p.id)
    };
    dev.shared.discard(key, id + 1000);
    assert!(
        fake.discards().is_empty(),
        "wrong id: nothing may be discarded"
    );
    dev.shared.discard(key, id);
    assert_eq!(fake.discards().len(), 1);
    drop(a);
    assert_eq!(
        fake.discards().len(),
        1,
        "second discard of the same URB is not issued again"
    );
}

/// Many URBs on a multi-threaded runtime, a kernel thread completing them at random while half of
/// the futures are dropped: every URB is accounted for and nothing leaks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stress_submit_complete_discard_races_do_not_leak() {
    let (fake, dev) = xbox();
    let dev = Arc::new(dev);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let kernel = {
        let (fake, stop) = (fake.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                for p in fake.pending() {
                    fake.try_complete(p, 0, &[1, 2, 3]);
                }
                std::thread::yield_now();
            }
        })
    };
    let mut tasks = Vec::new();
    for i in 0..8u32 {
        let dev = dev.clone();
        tasks.push(tokio::spawn(async move {
            let mut ok = 0u32;
            for n in 0..250u32 {
                let fut = dev.submit(bulk_in(4 + (i % 2) as u8, 64));
                if (n + i) % 3 == 0 {
                    drop(fut); // client unlinked
                } else if (n + i) % 3 == 1 {
                    let r = tokio::time::timeout(Duration::from_millis(1), fut).await;
                    ok += u32::from(
                        matches!(r, Ok(r) if r.status == 0 || r.status == status::UNLINKED),
                    );
                } else {
                    let r = fut.await;
                    assert!(r.status == 0 && r.data == vec![1, 2, 3], "{r:?}");
                    ok += 1;
                }
                tokio::task::yield_now().await;
            }
            ok
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    // Everything that was not completed by the "kernel" thread yet gets completed now.
    for _ in 0..200 {
        if dev.live_urbs() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    stop.store(true, Ordering::SeqCst);
    kernel.join().unwrap();
    assert_eq!(dev.live_urbs(), 0, "no URB slot leaked");
    assert!(fake.pending().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn identify_reads_vid_pid_and_serial() {
    let fake = FakeIo::new(testdata::xbox_02fe());
    let id = identify(&*fake).unwrap();
    assert_eq!((id.vendor_id, id.product_id), (0x045e, 0x02fe));
    assert_eq!(id.serial.as_deref(), Some("SN123"));
}
