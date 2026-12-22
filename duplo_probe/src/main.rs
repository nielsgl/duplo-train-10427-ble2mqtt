//! A one-shot BlueZ test, also repeatable via Home Assistant app stdin.
#![forbid(unsafe_code)]

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::io::{self, BufRead};
use tokio::sync::mpsc;

#[cfg(target_os = "linux")]
mod bluetooth;
#[cfg(target_os = "linux")]
mod protocol;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    adapter: String,
    #[serde(default)]
    train_address: String,
    scan_seconds: u64,
    pair: bool,
    #[serde(default)]
    allow_nearby_pairing: bool,
    #[serde(default)]
    remote_control: bool,
    #[serde(default)]
    auto_connect: bool,
    #[serde(default = "default_idle_minutes")]
    idle_minutes: u64,
}

fn default_idle_minutes() -> u64 {
    15
}

impl Options {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.allow_nearby_pairing || (self.train_address.is_empty() && !self.pair),
            "Nearby pairing requires an empty train_address and fixed-address pairing off"
        );
        ensure!(
            !self.remote_control
                || (!self.train_address.is_empty() && !self.pair && !self.allow_nearby_pairing),
            "Remote control requires a fixed bonded train address and both pairing options off"
        );
        ensure!(
            !self.auto_connect || self.remote_control,
            "Automatic connection requires remote control"
        );
        ensure!(
            (1..=60).contains(&self.idle_minutes),
            "Idle minutes must be 1–60"
        );
        let suffix = self.adapter.strip_prefix("hci").unwrap_or_default();
        ensure!(
            !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()),
            "Expected hci0, hci1, etc."
        );
        ensure!(
            (3..=60).contains(&self.scan_seconds),
            "Scan must be 3–60 seconds"
        );
        if self.train_address.is_empty() {
            ensure!(
                !self.pair,
                "Set train_address before enabling explicit pairing"
            );
        } else {
            let mut bytes = self.train_address.split(':');
            ensure!(
                bytes.clone().count() == 6
                    && bytes.all(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_hexdigit())),
                "Invalid train_address"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "command", rename_all = "lowercase")]
enum Command {
    Scan,
    Probe,
    Green,
    #[serde(rename = "pair_nearby")]
    PairNearby,
}

#[cfg(not(target_os = "linux"))]
async fn run(_: &Options, _: Command) -> Result<()> {
    anyhow::bail!("The Home Assistant probe requires Linux with BlueZ")
}

#[cfg(target_os = "linux")]
use bluetooth::run;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let options: Options = serde_json::from_slice(
        &std::fs::read("/data/options.json").context("Missing Home Assistant app options")?,
    )?;
    options.validate()?;
    if options.remote_control {
        #[cfg(target_os = "linux")]
        return bluetooth::remote::serve(&options).await;
        #[cfg(not(target_os = "linux"))]
        anyhow::bail!("Remote control requires Linux with BlueZ");
    }
    println!(
        "DUPLO Bluetooth Probe {}. No motor commands.",
        env!("CARGO_PKG_VERSION")
    );

    // A detached reader avoids hanging runtime shutdown on an open stdin pipe.
    let (tx, mut rx) = mpsc::channel(1);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            match serde_json::from_str::<Command>(&line) {
                Ok(command) => {
                    if tx.try_send(command).is_err() {
                        eprintln!("Busy. Dropped extra request.");
                    }
                }
                Err(_) => eprintln!("Expected scan, probe, green or pair_nearby"),
            }
        }
    });
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut command = if options.allow_nearby_pairing {
        Command::Scan
    } else {
        Command::Probe
    };
    loop {
        println!("Starting {command:?} on {}", options.adapter);
        let check = run(&options, command);
        tokio::pin!(check);
        let mut stopping = false;
        loop {
            tokio::select! {
                result = &mut check => {
                    if let Err(error) = result {
                        eprintln!("FAIL: {error:#}");
                    }
                    break;
                }
                // During shutdown allow the current test to finish cleanup.
                _ = terminate.recv(), if !stopping => stopping = true,
                Some(_) = rx.recv(), if !rx.is_closed() => eprintln!("Busy. Retry when ready."),
            }
        }
        if stopping {
            return Ok(());
        }
        println!("Ready. Wake the train and send probe to retry.");
        tokio::select! {
            _ = terminate.recv() => return Ok(()),
            next = rx.recv() => match next {
                Some(next) => command = next,
                None => return Ok(()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_requires_fixed_address_and_pairing_off() {
        let mut o: Options = serde_json::from_str(
            r#"{"adapter":"hci0","scan_seconds":5,"pair":false,"remote_control":true}"#,
        )
        .unwrap();
        assert!(o.validate().is_err());
        assert_eq!(o.idle_minutes, 15);
        o.train_address = "A1:B2:C3:D4:E5:FF".into();
        o.auto_connect = true;
        o.validate().unwrap();
        o.remote_control = false;
        assert!(o.validate().is_err());
        o.remote_control = true;
        o.idle_minutes = 0;
        assert!(o.validate().is_err());
        o.idle_minutes = 15;
        o.pair = true;
        assert!(o.validate().is_err());
        o.pair = false;
        o.allow_nearby_pairing = true;
        assert!(o.validate().is_err());
    }

    #[test]
    fn only_diagnostic_commands() {
        assert_eq!(
            serde_json::from_str::<Command>(r#"{"command":"green"}"#).unwrap(),
            Command::Green
        );
        for bad in ["forward", "boost", "stop", "backward", "pair"] {
            assert!(serde_json::from_value::<Command>(serde_json::json!({"command":bad})).is_err());
        }
    }

    #[test]
    fn pairing_requires_exact_address() {
        let mut o = Options {
            adapter: "hci0".into(),
            train_address: String::new(),
            scan_seconds: 10,
            pair: true,
            allow_nearby_pairing: false,
            remote_control: false,
            auto_connect: false,
            idle_minutes: 15,
        };
        assert!(o.validate().is_err());
        o.train_address = "A1:B2:C3:D4:E5:xx".into();
        assert!(o.validate().is_err());
        o.train_address = "A1:B2:C3:D4:E5:FF".into();
        o.validate().unwrap();
        o.allow_nearby_pairing = true;
        assert!(o.validate().is_err());
        o.pair = false;
        assert!(o.validate().is_err());
        o.train_address.clear();
        o.validate().unwrap();
        o.scan_seconds = 0;
        assert!(o.validate().is_err());
    }
}
