//! Print the ZMK split keyboard's per-half battery levels for the Plasma widget.
use anyhow::{Context, Result, bail, ensure};
use dbus::{
    Path as ObjectPath,
    arg::{PropMap, prop_cast},
    blocking::{Connection, stdintf::org_freedesktop_dbus::ObjectManager},
};
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

const BLUEZ: &str = "org.bluez";
/// `bluetoothctl info` shows the keyboard's address.
const DEVICE: &str = "/org/bluez/hci0/dev_EB_1A_45_AA_BD_9F";
const BATTERY_SERVICE: &str = "0000180f-0000-1000-8000-00805f9b34fb";
const BATTERY_LEVEL: &str = "00002a19-0000-1000-8000-00805f9b34fb";
const USER_DESCRIPTION: &str = "00002901-0000-1000-8000-00805f9b34fb";
const TIMEOUT: Duration = Duration::from_secs(10);

type Objects = HashMap<ObjectPath<'static>, HashMap<String, PropMap>>;

fn uuid<'a>(objects: &'a Objects, path: &ObjectPath<'static>, interface: &str) -> Option<&'a str> {
    prop_cast::<String>(objects.get(path)?.get(interface)?, "UUID").map(String::as_str)
}

/// Children of `parent` with `interface` and `wanted` UUID, in path order.
fn children<'a>(
    objects: &'a Objects,
    parent: &str,
    interface: &str,
    wanted: &str,
) -> Vec<&'a ObjectPath<'static>> {
    let prefix = format!("{parent}/");
    let mut paths: Vec<_> = objects
        .keys()
        .filter(|path| {
            path.strip_prefix(&prefix)
                .is_some_and(|rest| !rest.contains('/'))
                && uuid(objects, path, interface) == Some(wanted)
        })
        .collect();
    paths.sort();
    paths
}

fn read(connection: &Connection, path: &ObjectPath, interface: &str) -> Result<Vec<u8>> {
    let (value,): (Vec<u8>,) = connection
        .with_proxy(BLUEZ, path, TIMEOUT)
        .method_call(interface, "ReadValue", (PropMap::new(),))
        .with_context(|| format!("read {path}"))?;
    Ok(value)
}

fn levels(connection: &Connection) -> Result<Option<BTreeMap<String, u8>>> {
    let objects: Objects = connection
        .with_proxy(BLUEZ, "/", TIMEOUT)
        .get_managed_objects()
        .context("list BlueZ objects")?;
    let device = objects
        .get(&ObjectPath::from(DEVICE))
        .and_then(|interfaces| interfaces.get("org.bluez.Device1"))
        .context("the keyboard is not paired")?;
    if prop_cast::<bool>(device, "Connected") != Some(&true) {
        return Ok(None);
    }
    let mut levels = BTreeMap::new();
    for service in children(&objects, DEVICE, "org.bluez.GattService1", BATTERY_SERVICE) {
        for characteristic in children(
            &objects,
            service,
            "org.bluez.GattCharacteristic1",
            BATTERY_LEVEL,
        ) {
            let value = read(connection, characteristic, "org.bluez.GattCharacteristic1")?;
            let [level] = value[..] else {
                bail!("invalid battery level from {characteristic}");
            };
            ensure!(level <= 100, "invalid battery level from {characteristic}");
            let description = match children(
                &objects,
                characteristic,
                "org.bluez.GattDescriptor1",
                USER_DESCRIPTION,
            )
            .first()
            {
                Some(descriptor) => {
                    String::from_utf8(read(connection, descriptor, "org.bluez.GattDescriptor1")?)?
                }
                None => "Battery Level".into(),
            };
            ensure!(
                levels.insert(description.clone(), level).is_none(),
                "duplicate battery description: {description}"
            );
        }
    }
    Ok(Some(levels))
}

/// Print `{"description": level}`, or `null` when the keyboard is disconnected.
pub fn run() -> Result<()> {
    let connection = Connection::new_system().context("connect to the system bus")?;
    println!("{}", serde_json::to_string(&levels(&connection)?)?);
    Ok(())
}
