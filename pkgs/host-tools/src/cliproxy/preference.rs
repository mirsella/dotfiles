use super::pace::{Routing, Samples};
use anyhow::{Result, bail, ensure};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};

// The peer receives the setting, sparse readings and counts, never a credential.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Choice {
    pub mode: Routing,
    changed: i64,
    origin: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Sync {
    #[default]
    Pending,
    Off,
    Offline,
    PeerOff,
    Connected,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Preference {
    pub choice: Choice,
    pub sync: Sync,
}

impl Preference {
    pub fn read(dir: &Path) -> Result<Self> {
        let path = dir.join("claude-routing.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Current(Preference),
            Legacy(Routing),
        }
        Ok(match serde_json::from_slice(&std::fs::read(path)?)? {
            Stored::Current(p) => p,
            Stored::Legacy(mode) => Self {
                choice: Choice {
                    mode,
                    ..Choice::default()
                },
                ..Self::default()
            },
        })
    }

    pub fn shared(&self) -> Option<&Choice> {
        (self.sync != Sync::Off).then_some(&self.choice)
    }

    // One round trip updates both machines. Let the laptop initiate so a
    // sleeping laptop doesn't cause a stream of failed connections on main.
    pub fn periodic_sync(&self, host: &str) -> bool {
        host == "laptop" && self.sync != Sync::Off
    }

    pub fn accept(&mut self, peer: Option<Choice>) {
        if self.sync == Sync::Off {
            return;
        }
        if let Some(choice) = peer {
            if (choice.changed, &choice.origin) > (self.choice.changed, &self.choice.origin) {
                self.choice = choice;
            }
            self.sync = Sync::Connected;
        } else {
            self.sync = Sync::PeerOff;
        }
    }

    pub fn update(&mut self, mode: Option<Routing>, sync: Option<bool>) -> Result<bool> {
        let mode = mode.filter(|m| *m != self.choice.mode);
        let sync = sync.filter(|on| *on == (self.sync == Sync::Off));
        if mode.is_none() && sync.is_none() {
            return Ok(false);
        }
        // Reconnecting must not promote a stale local choice over a peer edit.
        if let Some(mode) = mode {
            self.choice = Choice {
                mode,
                changed: Utc::now().timestamp_millis().max(self.choice.changed + 1),
                origin: crate::monitoring::hostname()?,
            };
        }
        if let Some(enabled) = sync {
            self.sync = if enabled { Sync::Pending } else { Sync::Off };
        } else if self.sync != Sync::Off {
            self.sync = Sync::Pending;
        }
        Ok(self.sync == Sync::Pending)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Packet {
    pub choice: Option<Choice>,
    #[serde(flatten)]
    pub samples: Samples,
}

impl Packet {
    pub fn read(input: impl Read) -> Result<Self> {
        let packet: Self = serde_json::from_reader(input.take(2_000_000))?;
        if let Some(choice) = &packet.choice {
            ensure!(
                (choice.changed == 0 && choice.origin.is_empty())
                    || (matches!(choice.origin.as_str(), "main" | "laptop")
                        && (1..=Utc::now().timestamp_millis() + 60_000).contains(&choice.changed)),
                "invalid routing version from peer"
            );
        }
        Ok(packet)
    }
}

pub(super) fn send(packet: Packet) -> Result<Packet> {
    let peer = match crate::monitoring::hostname()?.as_str() {
        "main" => "laptop",
        "laptop" => "main",
        _ => bail!("no configured routing peer"),
    };
    let data = serde_json::to_vec(&packet)?;
    let mut child = Command::new("/usr/bin/timeout")
        .args([
            "12s",
            "/usr/bin/ssh",
            "-T",
            "-C",
            "-oBatchMode=yes",
            "-oConnectTimeout=3",
            "-oStrictHostKeyChecking=yes",
            peer,
            "~/.nix-profile/bin/host-tools cliproxy-route-claude --receive",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let sent = child.stdin.take().unwrap().write_all(&data);
    let output = child.wait_with_output()?;
    sent?;
    ensure!(
        output.status.success(),
        "{peer} sync exited {}",
        output.status
    );
    Packet::read(output.stdout.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_keeps_the_newest_routing_edit() -> Result<()> {
        let mut laptop = Preference::default();
        laptop.update(None, Some(false))?;
        let mut main = Preference::default();
        main.update(Some(Routing::UltraFirst), None)?;
        assert!(laptop.update(None, Some(true))?);
        laptop.accept(main.shared().cloned());
        assert_eq!(laptop.choice, main.choice);
        Ok(())
    }

    #[test]
    fn laptop_retries_offline_sync_and_both_hosts_can_push_edits() -> Result<()> {
        let mut p = Preference::default();
        assert!(p.periodic_sync("laptop"));
        assert!(!p.periodic_sync("main"));
        let initial = serde_json::to_vec(&Packet {
            choice: p.shared().cloned(),
            samples: Samples::default(),
        })?;
        assert_eq!(
            Packet::read(initial.as_slice())?.choice.as_ref(),
            p.shared()
        );
        assert!(!p.update(None, None)?);
        assert!(!p.update(Some(Routing::Auto), None)?);
        assert!(p.update(Some(Routing::MaxFirst), None)?);
        p.sync = Sync::Offline;
        assert!(p.periodic_sync("laptop"));
        assert!(!p.update(None, None)?);
        assert!(!p.update(None, Some(false))?);
        assert!(!p.periodic_sync("laptop"));
        assert!(!p.update(Some(Routing::Auto), None)?);
        Ok(())
    }

    #[test]
    fn offline_edits_converge_and_local_only_edits_stay_private() {
        let mut a = Preference::default();
        let mut b = Preference::default();
        a.choice = Choice {
            mode: Routing::MaxFirst,
            changed: 100,
            origin: "main".into(),
        };
        b.choice = Choice {
            mode: Routing::UltraFirst,
            changed: 100,
            origin: "laptop".into(),
        };
        a.accept(b.shared().cloned());
        b.accept(a.shared().cloned());
        assert_eq!(a.choice, b.choice);
        b.sync = Sync::Off;
        b.choice.mode = Routing::SoonestReset;
        b.accept(a.shared().cloned());
        assert_eq!(b.choice.mode, Routing::SoonestReset);
        assert!(b.shared().is_none());
        a.accept(b.shared().cloned());
        assert_eq!(a.sync, Sync::PeerOff);
        assert_eq!(a.choice.mode, Routing::MaxFirst);
    }
}
