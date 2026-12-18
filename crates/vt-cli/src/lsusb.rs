//! Human-readable descriptor dump, a short `lsusb -v`.

use std::fmt::Write;

use vt_client::descriptors::{ConfigDescriptor, EndpointType};
use vt_client::{ClientError, Device};

pub fn class_name(class: u8) -> &'static str {
    match class {
        0x00 => "(Defined at Interface level)",
        0x01 => "Audio",
        0x02 => "Communications",
        0x03 => "Human Interface Device",
        0x08 => "Mass Storage",
        0x09 => "Hub",
        0x0a => "CDC Data",
        0x0e => "Video",
        0xe0 => "Wireless",
        0xef => "Miscellaneous",
        0xfe => "Application Specific",
        0xff => "Vendor Specific Class",
        _ => "Unknown",
    }
}

fn speed_name(speed: u32) -> &'static str {
    match speed {
        1 => "low (1.5 Mb/s)",
        2 => "full (12 Mb/s)",
        3 => "high (480 Mb/s)",
        4 => "wireless",
        5 => "super (5 Gb/s)",
        6 => "super-plus (10 Gb/s)",
        _ => "unknown",
    }
}

fn ep_type(t: EndpointType) -> &'static str {
    match t {
        EndpointType::Control => "Control",
        EndpointType::Isochronous => "Isochronous",
        EndpointType::Bulk => "Bulk",
        EndpointType::Interrupt => "Interrupt",
    }
}

async fn string_or_empty(dev: &Device, index: u8, lang: Option<u16>) -> String {
    match (index, lang) {
        (0, _) | (_, None) => String::new(),
        (i, Some(l)) => dev.get_string(i, l).await.unwrap_or_default(),
    }
}

/// Enumerate `dev` over USB/IP and render its descriptors.
pub async fn describe(dev: &Device) -> Result<(String, ConfigDescriptor), ClientError> {
    let rec = dev.record();
    let dd = dev.get_device_descriptor().await?;
    let langid = dev
        .get_langids()
        .await
        .ok()
        .and_then(|l| l.first().copied());
    let cfg = dev.get_config_descriptor(0).await?;

    let mut out = String::new();
    // Writing to a String cannot fail.
    let _ = writeln!(
        out,
        "Bus {:03} Device {:03}: ID {:04x}:{:04x}  (busid {}, speed {})",
        rec.busnum,
        rec.devnum,
        dd.vendor_id,
        dd.product_id,
        rec.busid,
        speed_name(rec.speed)
    );
    let _ = writeln!(out, "Device Descriptor:");
    let _ = writeln!(
        out,
        "  bcdUSB              {:x}.{:02x}",
        dd.bcd_usb >> 8,
        dd.bcd_usb & 0xff
    );
    let _ = writeln!(
        out,
        "  bDeviceClass        {:#04x} {}",
        dd.device_class,
        class_name(dd.device_class)
    );
    let _ = writeln!(out, "  bDeviceSubClass     {:#04x}", dd.device_subclass);
    let _ = writeln!(out, "  bDeviceProtocol     {:#04x}", dd.device_protocol);
    let _ = writeln!(out, "  bMaxPacketSize0     {}", dd.max_packet_size0);
    let _ = writeln!(out, "  idVendor            {:#06x}", dd.vendor_id);
    let _ = writeln!(out, "  idProduct           {:#06x}", dd.product_id);
    let _ = writeln!(
        out,
        "  bcdDevice           {:x}.{:02x}",
        dd.bcd_device >> 8,
        dd.bcd_device & 0xff
    );
    let _ = writeln!(
        out,
        "  iManufacturer       {} {}",
        dd.manufacturer_index,
        string_or_empty(dev, dd.manufacturer_index, langid).await
    );
    let _ = writeln!(
        out,
        "  iProduct            {} {}",
        dd.product_index,
        string_or_empty(dev, dd.product_index, langid).await
    );
    let _ = writeln!(
        out,
        "  iSerial             {} {}",
        dd.serial_index,
        string_or_empty(dev, dd.serial_index, langid).await
    );
    let _ = writeln!(out, "  bNumConfigurations  {}", dd.num_configurations);
    let _ = writeln!(out, "  Configuration Descriptor:");
    let _ = writeln!(out, "    wTotalLength        {}", cfg.total_length);
    let _ = writeln!(out, "    bNumInterfaces      {}", cfg.num_interfaces);
    let _ = writeln!(out, "    bConfigurationValue {}", cfg.value);
    let _ = writeln!(out, "    bmAttributes        {:#04x}", cfg.attributes);
    let _ = writeln!(
        out,
        "    MaxPower            {} mA",
        cfg.max_power as u32 * 2
    );
    for i in &cfg.interfaces {
        let _ = writeln!(out, "    Interface Descriptor:");
        let _ = writeln!(out, "      bInterfaceNumber    {}", i.number);
        let _ = writeln!(out, "      bAlternateSetting   {}", i.alternate_setting);
        let _ = writeln!(out, "      bNumEndpoints       {}", i.endpoints.len());
        let _ = writeln!(
            out,
            "      bInterfaceClass     {:#04x} {}",
            i.class,
            class_name(i.class)
        );
        let _ = writeln!(out, "      bInterfaceSubClass  {:#04x}", i.subclass);
        let _ = writeln!(out, "      bInterfaceProtocol  {:#04x}", i.protocol);
        for e in &i.endpoints {
            let _ = writeln!(out, "      Endpoint Descriptor:");
            let _ = writeln!(
                out,
                "        bEndpointAddress    {:#04x}  EP {} {}",
                e.address,
                e.number(),
                if e.is_in() { "IN" } else { "OUT" }
            );
            let _ = writeln!(
                out,
                "        bmAttributes        {:#04x}  {}",
                e.attributes,
                ep_type(e.transfer_type())
            );
            let _ = writeln!(
                out,
                "        wMaxPacketSize      {:#06x}  {} bytes",
                e.max_packet_size,
                e.max_packet_size & 0x7ff
            );
            let _ = writeln!(out, "        bInterval           {}", e.interval);
        }
    }
    Ok((out, cfg))
}
