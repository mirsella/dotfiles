use crate::util;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, OpenOptions},
    net::UdpSocket,
    process::Command,
};

mod ryzen;
pub use ryzen::ryzenadj;

pub fn lid() -> Result<()> {
    let text = util::read("/proc/acpi/button/lid/LID0/state")?;
    let state = text
        .split_whitespace()
        .nth(1)
        .context("missing lid state")?;
    let (blank, fb) = match state {
        "open" => ("poke", "0\n"),
        "closed" => ("force", "4\n"),
        _ => bail!("Unexpected lid state: {state}"),
    };
    let tty = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty0")?;
    let status = Command::new("setterm")
        .args(["--term", "linux", "--blank", blank])
        .stdin(tty.try_clone()?)
        .stdout(tty)
        .status()?;
    ensure!(status.success(), "setterm exited {status}");
    fs::write("/sys/class/graphics/fb0/blank", fb)?;
    println!(
        "Lid {state}: console blank {blank}, framebuffer blank {}",
        fb.trim()
    );
    Ok(())
}

pub fn magic_packet(mac: &str) -> Result<Vec<u8>> {
    let bytes: Vec<_> = mac
        .split(':')
        .map(|part| {
            ensure!(part.len() == 2, "invalid MAC component");
            Ok(u8::from_str_radix(part, 16)?)
        })
        .collect::<Result<_>>()?;
    ensure!(bytes.len() == 6, "MAC must have six octets");
    let mut packet = vec![255; 6];
    for _ in 0..16 {
        packet.extend_from_slice(&bytes);
    }
    Ok(packet)
}

pub fn wol(mac: &str, destination: &str) -> Result<()> {
    let packet = magic_packet(mac)?;
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_broadcast(true)?;
    ensure!(
        socket.send_to(&packet, destination)? == packet.len(),
        "short WoL send"
    );
    println!("WOL sent to {mac} via {destination}");
    Ok(())
}
