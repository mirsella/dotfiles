//! The Marshall can connect over LE without audio (A2DP), or start playing
//! without volume control (AVRCP). Request only the missing profile.
use anyhow::{Context, Result, ensure};
use dbus::{
    Message, MessageType, Path as ObjectPath,
    arg::{PropMap, prop_cast},
    blocking::{
        Connection,
        stdintf::org_freedesktop_dbus::{ObjectManager, Properties, PropertiesPropertiesChanged},
    },
    message::SignalArgs,
    strings::BusName,
};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const BLUEZ: &str = "org.bluez";
/// The Marshall Acton II; `bluetoothctl devices` shows its address.
const DEVICE: &str = "/org/bluez/hci0/dev_54_B7_E5_C2_75_28";
const DEVICE_IFACE: &str = "org.bluez.Device1";
const CONTROL: &str = "org.bluez.MediaControl1";
const TRANSPORT: &str = "org.bluez.MediaTransport1";
const TIMEOUT: Duration = Duration::from_secs(20);
/// Give BlueZ two consecutive polls to bring up each profile on its own.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// BlueZ shows the level it had cached until the speaker reports its own, up to
/// about a second after the link comes up. Reading too soon would skip the cap.
const REPORT_DELAY: Duration = Duration::from_secs(3);
/// 40% of AVRCP's 0-127 range.
const MAX_VOLUME: u16 = 51;
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
const NOTIFICATION_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(2);

type Objects = HashMap<ObjectPath<'static>, HashMap<String, PropMap>>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Profile {
    A2dp,
    Avrcp,
}

#[derive(Default)]
struct Recovery {
    missing: Option<Profile>,
    audio: AudioAttempt,
    limit_pending: bool,
}

#[derive(Default)]
enum AudioAttempt {
    #[default]
    Ready,
    Retry,
    Requested,
    // Dismissal or an unavailable desktop must not trigger another attempt.
    Offered(Option<ReconnectPrompt>),
}

#[derive(Debug, PartialEq)]
enum Action<'a> {
    Connect(Profile),
    OfferReconnect,
    Lower(&'a ObjectPath<'static>, u16),
}

struct ReconnectPrompt {
    bus: Connection,
    owner: BusName<'static>,
    id: u32,
}

enum Response {
    Reconnect,
    Dismissed,
    Pending,
}

impl ReconnectPrompt {
    fn show() -> Result<Self> {
        let bus = Connection::new_session()?;
        bus.add_match_no_cb(&format!(
            "type='signal',sender='{NOTIFICATIONS}',path='{NOTIFICATION_PATH}',interface='{NOTIFICATIONS}'"
        ))?;
        let mut notify =
            Message::new_method_call(NOTIFICATIONS, NOTIFICATION_PATH, NOTIFICATIONS, "Notify")
                .map_err(anyhow::Error::msg)?;
        notify.append_all((
            "Bluetooth",
            0u32,
            "audio-speakers-bluetooth",
            "LU ACTON 2 audio unavailable",
            "The speaker connects to two devices at a time. If two are connected, disconnect one and try again.",
            vec!["reconnect", "Reconnect"],
            PropMap::new(),
            0i32,
        ));
        // Plasma can reuse notification IDs after a restart. Only handle or
        // close this ID on the server that actually returned it.
        let reply = bus
            .channel()
            .send_with_reply_and_block(notify, NOTIFICATION_TIMEOUT)?;
        let owner = reply
            .sender()
            .context("missing notification server")?
            .into_static();
        let id = reply.read1()?;
        ensure!(id != 0, "notification server returned reserved ID 0");
        Ok(Self { bus, owner, id })
    }

    // The session bus is independent of BlueZ. Drain only queued signals so
    // an unanswered notification never blocks speaker or disconnect events.
    fn response(&mut self) -> Result<Response> {
        while let Some(message) = self.bus.channel().blocking_pop_message(Duration::ZERO)? {
            if message.msg_type() != MessageType::Signal
                || message.sender().as_ref() != Some(&self.owner)
                || message.interface().as_deref() != Some(NOTIFICATIONS)
                || message.read1::<u32>().ok() != Some(self.id)
            {
                continue;
            }
            match message.member().as_deref() {
                Some("ActionInvoked") if message.read2::<u32, &str>()?.1 == "reconnect" => {
                    return Ok(Response::Reconnect);
                }
                Some("NotificationClosed") => {
                    self.id = 0;
                    return Ok(Response::Dismissed);
                }
                _ => (),
            }
        }
        Ok(Response::Pending)
    }
}

impl Drop for ReconnectPrompt {
    fn drop(&mut self) {
        if self.id != 0
            && let Err(error) = self
                .bus
                .with_proxy(&self.owner, NOTIFICATION_PATH, NOTIFICATION_TIMEOUT)
                .method_call::<(), _, _, _>(NOTIFICATIONS, "CloseNotification", (self.id,))
        {
            eprintln!("bluetooth-volume: close reconnect notification: {error}");
        }
    }
}

fn connected(props: &PropMap) -> bool {
    prop_cast::<bool>(props, "Connected") == Some(&true)
}

impl Recovery {
    fn observe<'a>(&mut self, objects: &'a Objects) -> Option<Action<'a>> {
        let device = ObjectPath::from(DEVICE);
        let Some(interfaces) = objects.get(&device).filter(|interfaces| {
            interfaces
                .get(DEVICE_IFACE)
                .is_some_and(|p| connected(p) && prop_cast::<bool>(p, "Trusted") == Some(&true))
        }) else {
            *self = Self::default();
            return None;
        };

        let Some((path, transport)) = objects.iter().find_map(|(path, interfaces)| {
            let props = interfaces.get(TRANSPORT)?;
            (prop_cast::<ObjectPath>(props, "Device") == Some(&device)).then_some((path, props))
        }) else {
            return self.request(Profile::A2dp);
        };
        if matches!(self.audio, AudioAttempt::Offered(_) | AudioAttempt::Retry) {
            self.audio = AudioAttempt::Requested;
        }
        if !interfaces.get(CONTROL).is_some_and(connected) {
            return self.request(Profile::Avrcp);
        }
        self.missing = None;
        // An idle workstation shares the speaker's volume with the playing
        // source. Consume the limit only on the first *local* playback.
        if !self.limit_pending || prop_cast::<String>(transport, "State")? != "active" {
            return None;
        }
        let volume = *prop_cast::<u16>(transport, "Volume")?;
        self.limit_pending = false;
        (volume > MAX_VOLUME).then_some(Action::Lower(path, volume))
    }

    fn request(&mut self, profile: Profile) -> Option<Action<'static>> {
        // A click confirms the retry, but only after observe has checked
        // that this trusted speaker still lacks an audio transport.
        let retry = profile == Profile::A2dp && matches!(self.audio, AudioAttempt::Retry);
        if self.missing.replace(profile) != Some(profile) && !retry {
            return None;
        }
        self.missing = None;
        if profile == Profile::A2dp {
            // BlueZ can accept ConnectProfile and still time out. Check for
            // an actual transport before offering a single manual retry.
            match self.audio {
                AudioAttempt::Ready | AudioAttempt::Retry => self.audio = AudioAttempt::Requested,
                AudioAttempt::Requested => {
                    self.audio = AudioAttempt::Offered(None);
                    return Some(Action::OfferReconnect);
                }
                AudioAttempt::Offered(_) => return None,
            }
        }
        Some(Action::Connect(profile))
    }

    // Catch short disconnects between polls and wake immediately for the
    // first playback after an idle repair. Never shorten the report delay.
    fn wait(&mut self, connection: &Connection, requested: bool) -> Result<()> {
        let deadline = Instant::now()
            + if requested {
                REPORT_DELAY
            } else {
                POLL_INTERVAL
            };
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            let timeout = if let AudioAttempt::Offered(Some(prompt)) = &mut self.audio {
                match prompt.response() {
                    Ok(Response::Reconnect) => {
                        println!("bluetooth-volume: reconnect requested from notification");
                        self.audio = AudioAttempt::Retry;
                        break;
                    }
                    Ok(Response::Dismissed) => self.audio = AudioAttempt::Offered(None),
                    Ok(Response::Pending) => (),
                    Err(error) => {
                        eprintln!("bluetooth-volume: read reconnect notification: {error}");
                        self.audio = AudioAttempt::Offered(None);
                    }
                }
                remaining.min(Duration::from_millis(500))
            } else {
                remaining
            };
            let Some(message) = connection.channel().blocking_pop_message(timeout)? else {
                continue;
            };
            let Some(event) = PropertiesPropertiesChanged::from_message(&message) else {
                continue;
            };
            let props = &event.changed_properties;
            if event.interface_name == DEVICE_IFACE
                && prop_cast::<bool>(props, "Connected") == Some(&false)
            {
                *self = Self::default();
            }
            if self.limit_pending
                && !requested
                && self.missing.is_none()
                && event.interface_name == TRANSPORT
                && prop_cast::<String>(props, "State").is_some_and(|s| s == "active")
            {
                break;
            }
        }
        Ok(())
    }
}

pub fn run() -> Result<()> {
    let connection = Connection::new_system().context("connect to the system bus")?;
    let changes = PropertiesPropertiesChanged::match_rule(None, None)
        .with_sender(BLUEZ)
        .with_namespaced_path(DEVICE);
    connection.add_match_no_cb(&changes.match_str())?;
    let mut recovery = Recovery::default();
    loop {
        let objects: Objects = connection
            .with_proxy(BLUEZ, "/", TIMEOUT)
            .get_managed_objects()
            .context("list BlueZ objects")?;
        let mut requested = false;
        match recovery.observe(&objects) {
            Some(Action::Connect(profile)) => {
                let (name, uuid) = match profile {
                    Profile::A2dp => ("A2DP", "0000110b-0000-1000-8000-00805f9b34fb"),
                    Profile::Avrcp => ("AVRCP", "0000110e-0000-1000-8000-00805f9b34fb"),
                };
                let device = connection.with_proxy(BLUEZ, DEVICE, TIMEOUT);
                match device.method_call(DEVICE_IFACE, "ConnectProfile", (uuid,)) {
                    Ok(()) => {
                        println!("bluetooth-volume: requested {name}");
                        recovery.limit_pending = true;
                        requested = true;
                    }
                    Err(error) => eprintln!("bluetooth-volume: connect {name}: {error}"),
                }
            }
            Some(Action::OfferReconnect) => match ReconnectPrompt::show() {
                Ok(prompt) => recovery.audio = AudioAttempt::Offered(Some(prompt)),
                Err(error) => eprintln!("bluetooth-volume: show reconnect notification: {error}"),
            },
            Some(Action::Lower(path, volume)) => {
                let transport = connection.with_proxy(BLUEZ, path, TIMEOUT);
                match transport.set(TRANSPORT, "Volume", MAX_VOLUME) {
                    Ok(()) => println!(
                        "bluetooth-volume: lowered the speaker from {volume} to {MAX_VOLUME} of 127"
                    ),
                    Err(error) => {
                        eprintln!("bluetooth-volume: lower the speaker's volume: {error}")
                    }
                }
            }
            None => (),
        }
        recovery.wait(&connection, requested)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::{RefArg, Variant};

    fn value(v: impl RefArg + 'static) -> Variant<Box<dyn RefArg>> {
        Variant(Box::new(v))
    }

    fn speaker(state: Option<&str>, control: bool, volume: u16) -> Objects {
        let mut objects = Objects::new();
        let device = ObjectPath::from(DEVICE);
        let interfaces = objects.entry(device.clone()).or_default();
        interfaces.insert(
            DEVICE_IFACE.into(),
            PropMap::from([
                ("Connected".into(), value(true)),
                ("Trusted".into(), value(true)),
            ]),
        );
        if let Some(state) = state {
            interfaces.insert(
                CONTROL.into(),
                PropMap::from([("Connected".into(), value(control))]),
            );
            objects
                .entry(ObjectPath::from(format!("{DEVICE}/sep1/fd0")))
                .or_default()
                .insert(
                    TRANSPORT.into(),
                    PropMap::from([
                        ("Device".into(), value(device)),
                        ("State".into(), value(state.to_owned())),
                        ("Volume".into(), value(volume)),
                    ]),
                );
        }
        objects
    }

    #[test]
    fn audio_request_is_once_per_connection_even_on_failure() {
        let mut recovery = Recovery::default();
        let le_only = speaker(None, false, 0);
        let playing = speaker(Some("active"), true, 60);
        assert_eq!(recovery.observe(&le_only), None);
        assert_eq!(recovery.observe(&playing), None);
        for _ in 0..2 {
            assert_eq!(recovery.observe(&le_only), None);
            assert_eq!(
                recovery.observe(&le_only),
                Some(Action::Connect(Profile::A2dp))
            );
            assert_eq!(recovery.observe(&le_only), None);
            assert_eq!(recovery.observe(&le_only), Some(Action::OfferReconnect));
            for _ in 0..4 {
                assert_eq!(recovery.observe(&le_only), None);
            }
            assert_eq!(recovery.observe(&playing), None);
            assert_eq!(recovery.observe(&Objects::new()), None);
        }
    }

    #[test]
    fn reconnect_rechecks_the_speaker_and_allows_one_more_attempt() {
        let le_only = speaker(None, false, 0);
        let mut recovery = Recovery {
            audio: AudioAttempt::Retry,
            ..Recovery::default()
        };
        assert_eq!(
            recovery.observe(&le_only),
            Some(Action::Connect(Profile::A2dp))
        );
        assert_eq!(recovery.observe(&le_only), None);
        assert_eq!(recovery.observe(&le_only), Some(Action::OfferReconnect));
        recovery.audio = AudioAttempt::Retry;
        assert_eq!(recovery.observe(&speaker(Some("idle"), true, 38)), None);
        assert_eq!(recovery.observe(&le_only), None);
        assert_eq!(recovery.observe(&le_only), Some(Action::OfferReconnect));
        recovery.audio = AudioAttempt::Retry;
        assert_eq!(recovery.observe(&Objects::new()), None);
        assert_eq!(recovery.observe(&le_only), None);
    }

    #[test]
    fn idle_repair_waits_for_local_playback_and_checks_volume_once() {
        for volume in [35, MAX_VOLUME, 60] {
            let mut recovery = Recovery::default();
            let idle = speaker(Some("idle"), false, 60);
            assert_eq!(recovery.observe(&idle), None);
            assert_eq!(
                recovery.observe(&idle),
                Some(Action::Connect(Profile::Avrcp))
            );
            recovery.limit_pending = true;
            assert_eq!(recovery.observe(&speaker(Some("idle"), true, 60)), None);
            let playing = speaker(Some("active"), true, volume);
            let action = recovery.observe(&playing);
            if volume > MAX_VOLUME {
                assert!(matches!(action, Some(Action::Lower(_, 60))));
            } else {
                assert_eq!(action, None);
            }
            assert_eq!(recovery.observe(&speaker(Some("active"), true, 62)), None);
        }
    }
}
