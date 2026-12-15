use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeMap, fs, process::Command, thread};

// Linux prints one cpuN line per online logical CPU. This counts the whole
// host, not just the CPUs available to the SSH process.
const SAMPLE: &str = "cat /proc/loadavg && grep -c '^cpu[0-9]' /proc/stat && grep -E '^(MemTotal|MemAvailable):' /proc/meminfo";
const HOSTS: [&str; 3] = ["main", "laptop", "predator"];

struct Sample {
    load: f64,
    ram: f64,
}

fn ram_percent(meminfo: &str) -> Result<f64> {
    let kib = |key| -> Result<u64> {
        let line = meminfo
            .lines()
            .find_map(|s| s.strip_prefix(key))
            .with_context(|| format!("missing {key}"))?;
        Ok(line
            .trim()
            .strip_suffix(" kB")
            .context("expected kB in meminfo")?
            .trim()
            .parse()?)
    };
    let total = kib("MemTotal:")?;
    let available = kib("MemAvailable:")?;
    ensure!(total > 0 && available <= total, "invalid available memory");
    Ok(100.0 * (total - available) as f64 / total as f64)
}

fn normalized_load(loadavg: &str, cpus: usize) -> Result<f64> {
    let load: f64 = loadavg
        .split_whitespace()
        .next()
        .context("missing one-minute load")?
        .parse()
        .context("invalid one-minute load")?;
    ensure!(load.is_finite() && load >= 0.0, "invalid one-minute load");
    ensure!(cpus > 0, "online CPU count is zero");
    Ok(load * 100.0 / cpus as f64)
}

fn parse_remote_sample(sample: &str) -> Result<Sample> {
    let (loadavg, rest) = sample.split_once('\n').context("missing load average")?;
    let (count, meminfo) = rest.split_once('\n').context("missing online CPU count")?;
    let cpus = count.trim().parse().context("invalid online CPU count")?;
    ensure!(meminfo.lines().count() == 2, "unexpected memory output");
    Ok(Sample {
        load: normalized_load(loadavg, cpus)?,
        ram: ram_percent(meminfo)?,
    })
}

fn sample_local() -> Result<Sample> {
    let loadavg = fs::read_to_string("/proc/loadavg").context("read /proc/loadavg")?;
    let stat = fs::read_to_string("/proc/stat").context("read /proc/stat")?;
    let cpus = stat
        .lines()
        .filter(|line| matches!(line.as_bytes(), [b'c', b'p', b'u', b'0'..=b'9', ..]))
        .count();
    Ok(Sample {
        load: normalized_load(&loadavg, cpus)?,
        ram: ram_percent(&fs::read_to_string("/proc/meminfo")?)?,
    })
}

fn sample_remote(host: &str) -> Result<Sample> {
    let output = Command::new("timeout")
        .args([
            "10s",
            "ssh",
            "-nT",
            "-oBatchMode=yes",
            "-oConnectTimeout=4",
            "-oStrictHostKeyChecking=yes",
            host,
            &format!("/bin/sh -c \"{SAMPLE}\""),
        ])
        .output()
        .with_context(|| format!("could not sample {host}"))?;
    ensure!(
        output.status.success(),
        "{host} load unavailable ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    std::str::from_utf8(&output.stdout)
        .context("load sample is not UTF-8")
        .and_then(parse_remote_sample)
        .with_context(|| format!("invalid load sample from {host}"))
}

fn report_all(local_host: &str, json: bool) -> Result<()> {
    ensure!(
        HOSTS.contains(&local_host),
        "unknown local host: {local_host}"
    );
    let loads = thread::scope(|scope| {
        let samples = HOSTS.map(|host| {
            scope.spawn(move || {
                if host == local_host {
                    sample_local().with_context(|| format!("could not sample {host} locally"))
                } else {
                    sample_remote(host)
                }
            })
        });
        samples.map(
            |sample| match sample.join().expect("load sampler panicked") {
                Ok(load) => Some(load),
                Err(error) => {
                    eprintln!("{error:#}");
                    None
                }
            },
        )
    });
    let by_host = HOSTS.into_iter().zip(loads);
    if json {
        // Keep the original load keys for existing widgets during upgrades.
        let mut data = BTreeMap::new();
        let mut ram = BTreeMap::new();
        for (host, sample) in by_host {
            data.insert(host, serde_json::json!(sample.as_ref().map(|s| s.load)));
            ram.insert(host, sample.map(|s| s.ram));
        }
        data.insert("ram", serde_json::json!(ram));
        println!("{}", serde_json::to_string(&data)?);
    } else {
        for (host, load) in by_host {
            match load {
                Some(sample) => println!("{host} load: {:.0}%", sample.load),
                None => println!("{host} load: unavailable"),
            }
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag, local_host] if flag == "--all" || flag == "--json" => {
            report_all(local_host, flag == "--json")
        }
        [target] if target == "local" || HOSTS.contains(&target.as_str()) => {
            let load = if target == "local" {
                sample_local()?
            } else {
                sample_remote(target)?
            };
            println!("{:.0}%", load.load);
            Ok(())
        }
        _ => bail!("usage: peer-load [main|laptop|predator|--all|--json]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_one_minute_load_per_cpu_and_can_exceed_capacity() {
        let sample = parse_remote_sample(
            "4.00 9.00 7.00 3/100 123\n8\nMemTotal:  8000 kB\nMemAvailable:  2000 kB\n",
        )
        .unwrap();
        assert_eq!(sample.load, 50.0);
        assert_eq!(sample.ram, 75.0);
        assert_eq!(normalized_load("4.00", 2).unwrap(), 200.0);
        assert!(ram_percent("MemTotal: 1 kB\nMemAvailable: 2 kB").is_err());
    }

    #[test]
    fn rejects_missing_or_invalid_samples() {
        for sample in ["", "4.00\n", "4.00\n0\n", "NaN\n8\n", "4.00\n8\nbanner\n"] {
            assert!(parse_remote_sample(sample).is_err(), "{sample:?}");
        }
    }
}
