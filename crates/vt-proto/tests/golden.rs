//! Golden byte vectors, hand-built from the kernel layout (docs/research.md section 4).

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use vt_proto::mgmt::*;
use vt_proto::urb::*;
use vt_proto::{MAX_ISO_PACKETS, MAX_TRANSFER_BUFFER, ProtoError};

/// "01 11 80 05" style hex, whitespace ignored.
fn hex(s: &str) -> Vec<u8> {
    let digits: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    assert!(digits.len().is_multiple_of(2), "odd hex length");
    digits
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect()
}

/// ASCII text NUL-padded to `n` bytes.
fn padded(s: &str, n: usize) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.resize(n, 0);
    v
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

async fn parse_cmd(bytes: &[u8]) -> Result<Command, ProtoError> {
    let mut r = bytes;
    read_command(&mut r).await
}

// ---------------------------------------------------------------- management phase

#[tokio::test]
async fn devlist_request_golden() {
    let golden = hex("0111 8005 00000000");
    assert_eq!(encode_mgmt_request(&MgmtRequest::DevList), golden);
    let mut r = &golden[..];
    assert_eq!(
        read_mgmt_request(&mut r).await.unwrap(),
        MgmtRequest::DevList
    );
}

#[tokio::test]
async fn import_request_golden() {
    let golden = cat(&[&hex("0111 8003 00000000"), &padded("1-2", 32)]);
    assert_eq!(golden.len(), 40);
    assert_eq!(
        encode_mgmt_request(&MgmtRequest::Import {
            busid: "1-2".into()
        }),
        golden
    );
    let mut r = &golden[..];
    assert_eq!(
        read_mgmt_request(&mut r).await.unwrap(),
        MgmtRequest::Import {
            busid: "1-2".into()
        }
    );
}

#[tokio::test]
async fn management_rejects_bad_version_and_unknown_opcode() {
    let mut r = &hex("0110 8005 00000000")[..];
    assert!(matches!(
        read_mgmt_request(&mut r).await,
        Err(ProtoError::BadVersion(0x0110))
    ));
    let mut r = &hex("0111 8006 00000000")[..];
    assert!(matches!(
        read_mgmt_request(&mut r).await,
        Err(ProtoError::UnknownCommand(0x8006))
    ));
}

/// One 312-byte device record, laid out by hand.
#[allow(clippy::too_many_arguments)]
fn record(
    path: &str,
    busid: &str,
    busnum: u32,
    devnum: u32,
    speed: u32,
    vid: u16,
    pid: u16,
    bcd: u16,
    class: [u8; 3],
    cfg: u8,
    ncfg: u8,
    nif: u8,
) -> Vec<u8> {
    let r = cat(&[
        &padded(path, 256),
        &padded(busid, 32),
        &busnum.to_be_bytes(),
        &devnum.to_be_bytes(),
        &speed.to_be_bytes(),
        &vid.to_be_bytes(),
        &pid.to_be_bytes(),
        &bcd.to_be_bytes(),
        &class,
        &[cfg, ncfg, nif],
    ]);
    assert_eq!(r.len(), 312);
    r
}

fn devlist_fixture() -> (Vec<u8>, Vec<ExportedDevice>) {
    let rec_a = record(
        "/sys/devices/pci0000:00/usb1/1-1",
        "1-1",
        1,
        2,
        3,
        0x045e,
        0x02fe,
        0x0100,
        [0xff, 0xff, 0xff],
        1,
        1,
        2,
    );
    let rec_b = record(
        "sim/none",
        "1-2",
        1,
        3,
        2,
        0x1209,
        0x0001,
        0x0200,
        [0, 0, 0],
        0,
        1,
        0,
    );
    let rec_c = record(
        "/dev/bus/usb/001/005",
        "1-3",
        1,
        5,
        5,
        0x1234,
        0xabcd,
        0x0310,
        [0xef, 0x02, 0x01],
        1,
        2,
        3,
    );
    let golden = cat(&[
        &hex("0111 0005 00000000 00000003"),
        &rec_a,
        &hex("ff ff ff 00  03 01 01 00"), // 2 interface records
        &rec_b,                           // 0 interface records
        &rec_c,
        &hex("01 01 01 00  0e 02 00 00  ff 00 00 00"), // 3 interface records
    ]);
    let devices = vec![
        ExportedDevice {
            device: DeviceRecord {
                path: "/sys/devices/pci0000:00/usb1/1-1".into(),
                busid: "1-1".into(),
                busnum: 1,
                devnum: 2,
                speed: 3,
                vendor_id: 0x045e,
                product_id: 0x02fe,
                bcd_device: 0x0100,
                device_class: 0xff,
                device_subclass: 0xff,
                device_protocol: 0xff,
                configuration_value: 1,
                num_configurations: 1,
                num_interfaces: 2,
            },
            interfaces: vec![
                InterfaceRecord {
                    class: 0xff,
                    subclass: 0xff,
                    protocol: 0xff,
                },
                InterfaceRecord {
                    class: 3,
                    subclass: 1,
                    protocol: 1,
                },
            ],
        },
        ExportedDevice {
            device: DeviceRecord {
                path: "sim/none".into(),
                busid: "1-2".into(),
                busnum: 1,
                devnum: 3,
                speed: 2,
                vendor_id: 0x1209,
                product_id: 0x0001,
                bcd_device: 0x0200,
                device_class: 0,
                device_subclass: 0,
                device_protocol: 0,
                configuration_value: 0,
                num_configurations: 1,
                num_interfaces: 0,
            },
            interfaces: vec![],
        },
        ExportedDevice {
            device: DeviceRecord {
                path: "/dev/bus/usb/001/005".into(),
                busid: "1-3".into(),
                busnum: 1,
                devnum: 5,
                speed: 5,
                vendor_id: 0x1234,
                product_id: 0xabcd,
                bcd_device: 0x0310,
                device_class: 0xef,
                device_subclass: 0x02,
                device_protocol: 0x01,
                configuration_value: 1,
                num_configurations: 2,
                num_interfaces: 3,
            },
            interfaces: vec![
                InterfaceRecord {
                    class: 1,
                    subclass: 1,
                    protocol: 1,
                },
                InterfaceRecord {
                    class: 0x0e,
                    subclass: 2,
                    protocol: 0,
                },
                InterfaceRecord {
                    class: 0xff,
                    subclass: 0,
                    protocol: 0,
                },
            ],
        },
    ];
    (golden, devices)
}

#[tokio::test]
async fn devlist_reply_golden_with_variable_interface_records() {
    let (golden, devices) = devlist_fixture();
    assert_eq!(golden.len(), 12 + 3 * 312 + 4 * (2 + 3));
    assert_eq!(encode_devlist_reply(&devices), golden);

    let mut r = &golden[..];
    let parsed = read_devlist_reply(&mut r).await.unwrap();
    assert_eq!(parsed, devices);
    assert!(r.is_empty(), "reader must consume exactly the reply");
}

#[tokio::test]
async fn devlist_reply_empty() {
    let golden = hex("0111 0005 00000000 00000000");
    assert_eq!(encode_devlist_reply(&[]), golden);
    let mut r = &golden[..];
    assert!(read_devlist_reply(&mut r).await.unwrap().is_empty());
}

#[tokio::test]
async fn devlist_reply_rejects_absurd_count_and_remote_status() {
    let mut r = &hex("0111 0005 00000000 ffffffff")[..];
    assert!(matches!(
        read_devlist_reply(&mut r).await,
        Err(ProtoError::TooLarge { .. })
    ));
    let mut r = &hex("0111 0005 00000001")[..];
    assert!(matches!(
        read_devlist_reply(&mut r).await,
        Err(ProtoError::Remote(1))
    ));
}

#[tokio::test]
async fn devlist_reply_truncated_in_interface_record_is_eof() {
    let (golden, _) = devlist_fixture();
    // cut in the middle of the first device's second interface record
    let cut = &golden[..12 + 312 + 4 + 2];
    let mut r = cut;
    assert!(read_devlist_reply(&mut r).await.unwrap_err().is_eof());
}

#[tokio::test]
async fn import_reply_success_golden_has_no_interface_records() {
    let golden = cat(&[
        &hex("0111 0003 00000000"),
        &record(
            "sim/echo",
            "1-1",
            1,
            1,
            3,
            0x1209,
            0x0001,
            0x0100,
            [0xff, 0, 0],
            1,
            1,
            1,
        ),
    ]);
    assert_eq!(golden.len(), 8 + 312);
    let dev = DeviceRecord {
        path: "sim/echo".into(),
        busid: "1-1".into(),
        busnum: 1,
        devnum: 1,
        speed: 3,
        vendor_id: 0x1209,
        product_id: 0x0001,
        bcd_device: 0x0100,
        device_class: 0xff,
        device_subclass: 0,
        device_protocol: 0,
        configuration_value: 1,
        num_configurations: 1,
        num_interfaces: 1,
    };
    assert_eq!(encode_import_reply(&Ok(dev.clone())), golden);
    let mut r = &golden[..];
    assert_eq!(read_import_reply(&mut r).await.unwrap(), Ok(dev.clone()));
    assert_eq!(dev.devid(), 0x0001_0001);
}

#[tokio::test]
async fn failed_import_reply_is_header_only() {
    // status 4 = ST_NODEV; nothing follows. A sentinel after it must stay unread.
    let wire = cat(&[&hex("0111 0003 00000004"), b"SENTINEL"]);
    assert_eq!(encode_import_reply(&Err(4)), wire[..8].to_vec());
    let mut r = &wire[..];
    assert_eq!(read_import_reply(&mut r).await.unwrap(), Err(4));
    assert_eq!(r, b"SENTINEL");
    // a "failed" reply can never be encoded with status 0
    assert_eq!(encode_import_reply(&Err(0))[4..8], [0, 0, 0, 5]);
}

// ---------------------------------------------------------------- URB phase

fn get_device_descriptor_submit() -> (Vec<u8>, CmdSubmit) {
    let golden = hex("00000001 00000007 00010002 00000001 00000000 \
         00000000 00000012 00000000 ffffffff 00000000 \
         80 06 00 01 00 00 12 00");
    let cmd = CmdSubmit {
        seqnum: 7,
        devid: 0x0001_0002,
        direction: Direction::In,
        ep: 0,
        transfer_flags: 0,
        transfer_buffer_length: 0x12,
        start_frame: 0,
        interval: 0,
        setup: [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00],
        data: vec![],
        iso: vec![],
    };
    (golden, cmd)
}

#[tokio::test]
async fn cmd_submit_in_control_golden() {
    let (golden, cmd) = get_device_descriptor_submit();
    assert_eq!(golden.len(), URB_HEADER_LEN);
    assert_eq!(
        encode_command(&Command::Submit(cmd.clone())).unwrap(),
        golden
    );
    assert_eq!(parse_cmd(&golden).await.unwrap(), Command::Submit(cmd));
}

#[tokio::test]
async fn cmd_submit_out_with_payload_golden() {
    let golden = cat(&[
        &hex("00000001 00000008 00010002 00000000 00000001 \
             00000040 00000005 00000000 ffffffff 00000000 \
             00 00 00 00 00 00 00 00"),
        b"hello",
    ]);
    let cmd = CmdSubmit {
        seqnum: 8,
        devid: 0x0001_0002,
        direction: Direction::Out,
        ep: 1,
        transfer_flags: 0x40, // URB_ZERO_PACKET
        transfer_buffer_length: 5,
        start_frame: 0,
        interval: 0,
        setup: [0; 8],
        data: b"hello".to_vec(),
        iso: vec![],
    };
    assert_eq!(
        encode_command(&Command::Submit(cmd.clone())).unwrap(),
        golden
    );
    assert_eq!(parse_cmd(&golden).await.unwrap(), Command::Submit(cmd));
}

#[tokio::test]
async fn cmd_submit_iso_out_golden() {
    // 2 ISO packets in an 8-byte buffer; payload first, then the descriptors.
    let golden = cat(&[
        &hex("00000001 00000009 00010002 00000000 00000003 \
             00000000 00000008 0000002a 00000002 00000001 \
             00 00 00 00 00 00 00 00"),
        &hex("0102030405060708"),
        &hex("00000000 00000004 00000000 00000000"),
        &hex("00000004 00000004 00000000 00000000"),
    ]);
    let cmd = CmdSubmit {
        seqnum: 9,
        devid: 0x0001_0002,
        direction: Direction::Out,
        ep: 3,
        transfer_flags: 0,
        transfer_buffer_length: 8,
        start_frame: 0x2a,
        interval: 1,
        setup: [0; 8],
        data: vec![1, 2, 3, 4, 5, 6, 7, 8],
        iso: vec![
            IsoDescriptor {
                offset: 0,
                length: 4,
                actual_length: 0,
                status: 0,
            },
            IsoDescriptor {
                offset: 4,
                length: 4,
                actual_length: 0,
                status: 0,
            },
        ],
    };
    assert_eq!(
        encode_command(&Command::Submit(cmd.clone())).unwrap(),
        golden
    );
    assert_eq!(parse_cmd(&golden).await.unwrap(), Command::Submit(cmd));
}

#[tokio::test]
async fn cmd_unlink_golden() {
    let golden = hex("00000002 0000000a 00010002 00000000 00000000 \
         00000007 \
         00000000 00000000 00000000 00000000 00000000 00000000");
    assert_eq!(golden.len(), URB_HEADER_LEN);
    let cmd = CmdUnlink {
        seqnum: 10,
        devid: 0x0001_0002,
        direction: Direction::Out,
        ep: 0,
        unlink_seqnum: 7,
    };
    assert_eq!(
        encode_command(&Command::Unlink(cmd.clone())).unwrap(),
        golden
    );
    assert_eq!(parse_cmd(&golden).await.unwrap(), Command::Unlink(cmd));
}

#[tokio::test]
async fn ret_submit_in_golden() {
    let golden = cat(&[
        &hex("00000003 00000007 00000000 00000000 00000000 \
             00000000 00000004 00000000 ffffffff 00000000 \
             00 00 00 00 00 00 00 00"),
        &hex("12 01 00 02"),
    ]);
    let ret = RetSubmit {
        seqnum: 7,
        actual_length: 4,
        data: vec![0x12, 1, 0, 2],
        ..Default::default()
    };
    assert_eq!(encode_reply(&Reply::Submit(ret.clone())).unwrap(), golden);
    let mut r = &golden[..];
    assert_eq!(
        read_reply(&mut r, |seq| seq == 7).await.unwrap(),
        Reply::Submit(ret)
    );
    assert!(r.is_empty());
}

#[tokio::test]
async fn ret_submit_out_has_no_payload_and_reader_honours_has_payload() {
    // OUT completion: actual_length = 5 bytes written, nothing follows.
    let golden = hex("00000003 00000008 00000000 00000000 00000000 \
         00000000 00000005 00000000 ffffffff 00000000 \
         00 00 00 00 00 00 00 00");
    let ret = RetSubmit {
        seqnum: 8,
        actual_length: 5,
        ..Default::default()
    };
    assert_eq!(encode_reply(&Reply::Submit(ret.clone())).unwrap(), golden);
    let mut r = &golden[..];
    assert_eq!(
        read_reply(&mut r, |_| false).await.unwrap(),
        Reply::Submit(ret)
    );
}

#[tokio::test]
async fn ret_submit_error_status_negative_epipe() {
    let golden = hex("00000003 0000000b 00000000 00000000 00000000 \
         ffffffe0 00000000 00000000 ffffffff 00000000 \
         00 00 00 00 00 00 00 00");
    let ret = RetSubmit {
        seqnum: 11,
        status: -32,
        ..Default::default()
    };
    assert_eq!(encode_reply(&Reply::Submit(ret.clone())).unwrap(), golden);
    let mut r = &golden[..];
    assert_eq!(
        read_reply(&mut r, |_| true).await.unwrap(),
        Reply::Submit(ret)
    );
}

#[tokio::test]
async fn ret_submit_iso_in_golden() {
    let golden = cat(&[
        &hex("00000003 0000000c 00000000 00000000 00000000 \
             00000000 00000006 00000064 00000002 00000001 \
             00 00 00 00 00 00 00 00"),
        &hex("aa bb cc dd ee ff"), // compacted: 4 + 2 bytes
        &hex("00000000 00000004 00000004 00000000"),
        &hex("00000004 00000004 00000002 00000000"),
    ]);
    let ret = RetSubmit {
        seqnum: 12,
        status: 0,
        actual_length: 6,
        start_frame: 100,
        error_count: 1,
        data: hex("aabbccddeeff"),
        iso: vec![
            IsoDescriptor {
                offset: 0,
                length: 4,
                actual_length: 4,
                status: 0,
            },
            IsoDescriptor {
                offset: 4,
                length: 4,
                actual_length: 2,
                status: 0,
            },
        ],
    };
    assert_eq!(encode_reply(&Reply::Submit(ret.clone())).unwrap(), golden);
    let mut r = &golden[..];
    assert_eq!(
        read_reply(&mut r, |_| true).await.unwrap(),
        Reply::Submit(ret)
    );
}

#[tokio::test]
async fn ret_unlink_golden_econnreset_and_zero() {
    let reset = hex("00000004 0000000a 00000000 00000000 00000000 \
         ffffff98 \
         00000000 00000000 00000000 00000000 00000000 00000000");
    assert_eq!(reset.len(), URB_HEADER_LEN);
    let ret = RetUnlink {
        seqnum: 10,
        status: -104,
    };
    assert_eq!(encode_reply(&Reply::Unlink(ret)).unwrap(), reset);
    let mut r = &reset[..];
    assert_eq!(
        read_reply(&mut r, |_| false).await.unwrap(),
        Reply::Unlink(ret)
    );

    let zero = hex("00000004 0000000b 00000000 00000000 00000000 00000000 \
         00000000 00000000 00000000 00000000 00000000 00000000");
    let ret = RetUnlink {
        seqnum: 11,
        status: 0,
    };
    assert_eq!(encode_reply(&Reply::Unlink(ret)).unwrap(), zero);
}

// ---------------------------------------------------------------- bounds and hostile input

fn submit_header(dir: u32, ep: u32, buf_len: u32, packets: u32) -> Vec<u8> {
    cat(&[
        &hex("00000001 00000001 00010002"),
        &dir.to_be_bytes(),
        &ep.to_be_bytes(),
        &hex("00000000"),
        &buf_len.to_be_bytes(),
        &hex("00000000"),
        &packets.to_be_bytes(),
        &hex("00000000 0000000000000000"),
    ])
}

#[tokio::test]
async fn transfer_buffer_is_capped_at_16_mib() {
    let max = MAX_TRANSFER_BUFFER as u32;
    // exactly at the cap an IN request is fine (no payload follows)
    assert!(
        parse_cmd(&submit_header(1, 1, max, 0xffff_ffff))
            .await
            .is_ok()
    );
    // one byte over is refused before any payload is read
    let over = submit_header(0, 1, max + 1, 0xffff_ffff);
    assert!(matches!(
        parse_cmd(&over).await,
        Err(ProtoError::TooLarge { .. })
    ));
    let huge = submit_header(1, 1, 0x7fff_ffff, 0xffff_ffff);
    assert!(matches!(
        parse_cmd(&huge).await,
        Err(ProtoError::TooLarge { .. })
    ));
    // negative length (sign bit set)
    let neg = submit_header(1, 1, 0x8000_0000, 0xffff_ffff);
    assert!(matches!(parse_cmd(&neg).await, Err(ProtoError::Invalid(_))));
}

#[tokio::test]
async fn iso_packet_count_is_capped_at_1024() {
    let ok = {
        let mut v = submit_header(1, 1, 1024, MAX_ISO_PACKETS as u32);
        for i in 0..MAX_ISO_PACKETS as u32 {
            v.extend_from_slice(&cat(&[&i.to_be_bytes(), &1u32.to_be_bytes(), &[0; 8]]));
        }
        v
    };
    match parse_cmd(&ok).await.unwrap() {
        Command::Submit(s) => assert_eq!(s.iso.len(), MAX_ISO_PACKETS),
        other => panic!("{other:?}"),
    }
    let over = submit_header(1, 1, 1024, MAX_ISO_PACKETS as u32 + 1);
    assert!(matches!(
        parse_cmd(&over).await,
        Err(ProtoError::TooLarge { .. })
    ));
    // negative packet count other than -1
    let neg = submit_header(1, 1, 8, 0xffff_fffe);
    assert!(matches!(parse_cmd(&neg).await, Err(ProtoError::Invalid(_))));
}

#[tokio::test]
async fn iso_descriptor_outside_buffer_is_rejected() {
    let mut v = submit_header(1, 1, 8, 1);
    v.extend_from_slice(&hex("00000006 00000004 00000000 00000000")); // 6 + 4 > 8
    assert!(matches!(parse_cmd(&v).await, Err(ProtoError::Invalid(_))));
}

#[tokio::test]
async fn bad_fields_are_rejected() {
    assert!(matches!(
        parse_cmd(&submit_header(2, 1, 0, 0xffff_ffff)).await,
        Err(ProtoError::Invalid(_))
    ));
    assert!(matches!(
        parse_cmd(&submit_header(1, 16, 0, 0xffff_ffff)).await,
        Err(ProtoError::Invalid(_))
    ));
    let mut unknown = submit_header(1, 1, 0, 0xffff_ffff);
    unknown[3] = 9;
    assert!(matches!(
        parse_cmd(&unknown).await,
        Err(ProtoError::UnknownCommand(9))
    ));
}

#[tokio::test]
async fn encoder_enforces_the_same_bounds() {
    let mut cmd = get_device_descriptor_submit().1;
    cmd.transfer_buffer_length = MAX_TRANSFER_BUFFER as u32 + 1;
    assert!(encode_command(&Command::Submit(cmd.clone())).is_err());
    cmd.transfer_buffer_length = 8;
    cmd.iso = vec![IsoDescriptor::default(); MAX_ISO_PACKETS + 1];
    assert!(encode_command(&Command::Submit(cmd.clone())).is_err());
    cmd.iso.clear();
    cmd.direction = Direction::Out; // data.len() (0) != transfer_buffer_length (8)
    assert!(encode_command(&Command::Submit(cmd)).is_err());
}

#[tokio::test]
async fn truncated_streams_are_eof_not_panics() {
    let golden = cat(&[
        &hex("00000001 00000008 00010002 00000000 00000001 \
             00000000 00000005 00000000 ffffffff 00000000 \
             00 00 00 00 00 00 00 00"),
        b"hello",
    ]);
    for cut in 0..golden.len() {
        let err = parse_cmd(&golden[..cut]).await.unwrap_err();
        assert!(err.is_eof(), "cut at {cut}: {err:?}");
    }
    // a header claiming 16 MiB with no payload must fail without allocating that much
    let claim = submit_header(0, 1, MAX_TRANSFER_BUFFER as u32, 0xffff_ffff);
    assert!(parse_cmd(&claim).await.unwrap_err().is_eof());
}

#[tokio::test]
async fn fragmented_delivery_one_byte_at_a_time() {
    let (mut tx, mut rx) = tokio::io::duplex(8);
    let (golden, cmd) = {
        let bytes = cat(&[
            &hex("00000001 00000008 00010002 00000000 00000001 \
                 00000000 00000005 00000000 ffffffff 00000000 \
                 00 00 00 00 00 00 00 00"),
            b"hello",
        ]);
        let Command::Submit(c) = parse_cmd(&bytes).await.unwrap() else {
            unreachable!()
        };
        (bytes, c)
    };
    let writer = tokio::spawn(async move {
        for b in golden {
            tx.write_all(&[b]).await.unwrap();
            tokio::task::yield_now().await;
        }
    });
    assert_eq!(read_command(&mut rx).await.unwrap(), Command::Submit(cmd));
    writer.await.unwrap();
    let mut rest = Vec::new();
    rx.read_to_end(&mut rest).await.unwrap();
    assert!(rest.is_empty());
}

#[tokio::test]
async fn reply_reader_bounds_actual_length() {
    let big = hex("00000003 00000001 00000000 00000000 00000000 \
         00000000 01000001 00000000 ffffffff 00000000 \
         00 00 00 00 00 00 00 00");
    let mut r = &big[..];
    assert!(matches!(
        read_reply(&mut r, |_| true).await,
        Err(ProtoError::TooLarge { .. })
    ));
    let neg = hex("00000003 00000001 00000000 00000000 00000000 \
         00000000 ffffffff 00000000 ffffffff 00000000 \
         00 00 00 00 00 00 00 00");
    let mut r = &neg[..];
    assert!(matches!(
        read_reply(&mut r, |_| true).await,
        Err(ProtoError::Invalid(_))
    ));
}
