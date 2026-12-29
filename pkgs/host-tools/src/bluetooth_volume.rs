//! Restore a Bluetooth speaker's volume link (AVRCP) when only its audio link
//! came up. Without it the speaker ignores the desktop's volume.
use anyhow::{Context, Result};
use dbus::{
    Path as ObjectPath,
    arg::{PropMap, prop_cast},
    blocking::{
        Connection,
        stdintf::org_freedesktop_dbus::{ObjectManager, Properties},
    },
};
use std::{collections::HashMap, thread, time::Duration};

const BLUEZ: &str = "org.bluez";
/// The Marshall Acton II; `bluetoothctl devices` shows its address.
const DEVICE: &str = "/org/bluez/hci0/dev_54_B7_E5_C2_75_28";
const TRANSPORT: &str = "org.bluez.MediaTransport1";
const AVRCP: &str = "0000110e-0000-1000-8000-00805f9b34fb";
const TIMEOUT: Duration = Duration::from_secs(20);
/// The link normally follows the audio by itself, so act only when it is
/// missing on two polls in a row.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// BlueZ shows the level it had cached until the speaker reports its own, up to
/// about a second after the link comes up. Reading too soon would skip the cap.
const REPORT_DELAY: Duration = Duration::from_secs(3);
/// 40% of AVRCP's 0-127 range.
const MAX_VOLUME: u16 = 51;

type Objects = HashMap<ObjectPath<'static>, HashMap<String, PropMap>>;

/// The device's audio transport, when it has one but no volume link.
fn transport_without_link(objects: &Objects) -> Option<&ObjectPath<'static>> {
    let control = objects
        .get(&ObjectPath::from(DEVICE))?
        .get("org.bluez.MediaControl1")?;
    if prop_cast::<bool>(control, "Connected") != Some(&false) {
        return None;
    }
    let prefix = format!("{DEVICE}/");
    objects
        .iter()
        .find(|(path, interfaces)| path.starts_with(&prefix) && interfaces.contains_key(TRANSPORT))
        .map(|(path, _)| path)
}

fn restore(connection: &Connection, transport: &ObjectPath<'static>) -> Result<()> {
    let () = connection
        .with_proxy(BLUEZ, DEVICE, TIMEOUT)
        .method_call("org.bluez.Device1", "ConnectProfile", (AVRCP,))
        .context("connect AVRCP")?;
    println!("bluetooth-volume: restored the volume link");
    thread::sleep(REPORT_DELAY);
    let transport = connection.with_proxy(BLUEZ, transport, TIMEOUT);
    let state: String = transport
        .get(TRANSPORT, "State")
        .context("read the audio state")?;
    // The other workstation may be the one playing; leave its volume alone.
    if state != "active" {
        return Ok(());
    }
    let volume: u16 = transport
        .get(TRANSPORT, "Volume")
        .context("read the speaker's volume")?;
    if volume > MAX_VOLUME {
        transport
            .set(TRANSPORT, "Volume", MAX_VOLUME)
            .context("lower the speaker's volume")?;
        println!("bluetooth-volume: lowered the speaker from {volume} to {MAX_VOLUME} of 127");
    }
    Ok(())
}

pub fn run() -> Result<()> {
    let connection = Connection::new_system().context("connect to the system bus")?;
    let mut missing = false;
    loop {
        let objects: Objects = connection
            .with_proxy(BLUEZ, "/", TIMEOUT)
            .get_managed_objects()
            .context("list BlueZ objects")?;
        let transport = transport_without_link(&objects);
        if let Some(transport) = transport.filter(|_| missing) {
            missing = false;
            if let Err(error) = restore(&connection, transport) {
                eprintln!("bluetooth-volume: {error:#}");
            }
        } else {
            missing = transport.is_some();
        }
        thread::sleep(POLL_INTERVAL);
    }
}
