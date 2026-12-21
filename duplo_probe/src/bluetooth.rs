use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use bluez_async::{
    AdapterId, BluetoothEvent, BluetoothSession, CharacteristicEvent, CharacteristicId,
    DeviceEvent, DeviceInfo, DiscoveryFilter, Transport, WriteOptions, WriteType,
};
use futures_util::StreamExt;
use tokio::time::{sleep, timeout};

use crate::protocol::{BATTERY, CHARACTERISTIC, GREEN, LEGO, SERVICE, battery};
use crate::{Command, Options};

pub async fn run(options: &Options, command: Command) -> Result<()> {
    let (_io, session) = BluetoothSession::new()
        .await
        .context("Cannot access host D-Bus. Check host_dbus and /run/dbus/system_bus_socket")?;
    let adapter = timeout(Duration::from_secs(8), session.get_adapters())
        .await
        .context("BlueZ timed out")??
        .into_iter()
        .find(|a| a.id.to_string() == options.adapter)
        .context("Adapter missing in BlueZ. Check the adapter name in HA Bluetooth settings")?;
    println!(
        "ADAPTER {} {} powered={}",
        adapter.id, adapter.modalias, adapter.powered
    );
    ensure!(adapter.powered, "Adapter is off. Check Bluetooth in HA.");

    let mut devices = scan(&session, &adapter.id, options.scan_seconds).await?;
    // A remote tap can arrive before the first advertisement after power-on.
    // Extend only short, empty scans. Never repeat a connection or a write.
    if command == Command::Green && devices.is_empty() && options.scan_seconds <= 15 {
        println!("No LEGO advertisement yet. Scanning once more for the remote test.");
        devices = scan(&session, &adapter.id, options.scan_seconds).await?;
    }
    let candidates: Vec<_> = devices
        .iter()
        .filter(|d| {
            let name = d.name.as_deref().unwrap_or("");
            let matches = eligible(name, &d.mac_address.to_string(), &options.train_address);
            println!(
                "LEGO {} name={:?} RSSI={:?} paired={} bonded={} selected={matches}",
                d.mac_address, name, d.rssi, d.paired, d.bonded
            );
            matches
        })
        .collect();
    if command == Command::Scan {
        return Ok(());
    }
    let train = match candidates.as_slice() {
        [] if devices.is_empty() => {
            bail!("No fresh LEGO advertisement. Wake the train, close the LEGO app and retry.")
        }
        [] => bail!("No matching train. Confirm the LEGO address above and set train_address."),
        [train] if devices.len() == 1 || !options.train_address.is_empty() => *train,
        _ => bail!("Multiple LEGO hubs nearby. Set train_address to select one."),
    };
    let id = &train.id;
    let current = session.get_device_info(id).await?;
    ensure!(
        current.mac_address == train.mac_address,
        "Train address changed after discovery. Retry with the confirmed address."
    );
    ensure!(
        !current.connected,
        "Already connected. Leaving the existing connection alone."
    );
    println!("Connecting to {}", train.mac_address);
    let result = timeout(
        Duration::from_secs(45),
        exchange(&session, &current, options.pair, command),
    )
    .await;
    // Connect can time out after the link came up but before service discovery.
    // Always release the selected link, even when notification setup failed.
    match timeout(Duration::from_secs(5), session.disconnect(id)).await {
        Ok(Ok(())) => println!("Released train connection"),
        Ok(Err(e)) => eprintln!("Disconnect: {e}"),
        Err(_) => eprintln!("Disconnect timed out"),
    }
    result.context("Connection or service discovery timed out")?
}

fn eligible(name: &str, address: &str, target: &str) -> bool {
    if target.is_empty() {
        let name = name.to_ascii_lowercase();
        name.contains("duplo") && name.contains("train")
    } else {
        address.eq_ignore_ascii_case(target)
    }
}

async fn scan(
    session: &BluetoothSession,
    adapter: &AdapterId,
    seconds: u64,
) -> Result<Vec<DeviceInfo>> {
    // Listen before starting discovery and exclude cached, absent devices.
    let mut events = session.adapter_event_stream(adapter).await?;
    let filter = DiscoveryFilter {
        transport: Some(Transport::Le),
        duplicate_data: Some(true),
        ..Default::default()
    };
    session
        .start_discovery_on_adapter_with_filter(adapter, &filter)
        .await
        .context("BlueZ refused discovery")?;
    println!("SCAN listening for {seconds}s");
    let mut fresh = HashSet::new();
    let deadline = sleep(Duration::from_secs(seconds));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            event = events.next() => match event {
                Some(BluetoothEvent::Device { id, event: DeviceEvent::Discovered
                    | DeviceEvent::Rssi { .. } | DeviceEvent::ManufacturerData { .. }
                    | DeviceEvent::ServiceData { .. } | DeviceEvent::Services { .. }
                }) if id.adapter() == *adapter => {fresh.insert(id);}
                Some(_) => (),
                None => break,
            },
        }
    }
    // Snapshot while discovery is still active, then release only our scan.
    let snapshot = session.get_devices_on_adapter(adapter).await;
    session
        .stop_discovery_on_adapter(adapter)
        .await
        .context("Cannot release BlueZ discovery session")?;
    let devices: Vec<_> = snapshot?
        .into_iter()
        .filter(|d| {
            fresh.contains(&d.id)
                && (d.manufacturer_data.contains_key(&LEGO) || d.services.contains(&SERVICE))
        })
        .collect();
    println!("SCAN fresh={} LEGO={}", fresh.len(), devices.len());
    Ok(devices)
}

async fn exchange(
    session: &BluetoothSession,
    train: &DeviceInfo,
    pair: bool,
    command: Command,
) -> Result<()> {
    let id = &train.id;
    let connected = if pair && !train.paired {
        println!("PAIR requesting explicit pairing for {}", train.mac_address);
        session
            .pair_with_timeout(id, Duration::from_secs(20))
            .await
            .context("BlueZ pairing failed or services did not resolve. Check the host pairing agent and train availability.")?;
        let status = session.get_device_info(id).await?;
        println!("PAIR paired={} bonded={}", status.paired, status.bonded);
        ensure!(status.paired, "Pairing not confirmed by BlueZ");
        status.connected
    } else {
        train.connected
    };
    if !connected {
        session
            .connect_with_timeout(id, Duration::from_secs(15))
            .await
            .context("BlueZ connect failed")?;
    }
    let info = session.get_device_info(id).await?;
    ensure!(
        info.connected,
        "Train disconnected before notification setup"
    );
    ensure!(
        !pair || info.paired,
        "Pairing not confirmed after connection"
    );
    println!("CONNECTED paired={} bonded={}", info.paired, info.bonded);
    let ch = session
        .get_service_characteristic_by_uuid(id, SERVICE, CHARACTERISTIC)
        .await
        .context("LEGO service or characteristic missing")?;
    let mut events = session.characteristic_event_stream(&ch.id).await?;
    if let Err(error) = session.start_notify(&ch.id).await {
        let hint = if info.paired {
            "Check the link and close other controllers."
        } else {
            "Train was unpaired at connection. Verify the address before considering explicit pairing."
        };
        return Err(error).context(format!("LEGO notification subscription failed. {hint}"));
    }
    println!("GATT LEGO notifications enabled");
    let result = async {
        sleep(Duration::from_millis(250)).await;
        write(session, &ch.id, &BATTERY)
            .await
            .context("Battery request failed")?;
        let level = timeout(Duration::from_secs(6), async {
            while let Some(event) = events.next().await {
                if let BluetoothEvent::Characteristic {
                    id,
                    event: CharacteristicEvent::Value { value },
                } = event
                    && id == ch.id
                    && let Some(level) = battery(&value)
                {
                    return Some(level);
                }
            }
            None
        })
        .await
        .context("No battery reply. Verify train identity and consider explicit pairing.")?
        .context("Notification stream closed")?;
        println!("PASS train battery={level}%");
        if command == Command::Green {
            write(session, &ch.id, &GREEN)
                .await
                .context("LED write failed")?;
            println!("Green LED request sent. Verify the light on the train.");
            sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    }
    .await;
    if let Err(e) = session.stop_notify(&ch.id).await {
        eprintln!("Stop notifications: {e}");
    }
    result
}

async fn write(session: &BluetoothSession, id: &CharacteristicId, frame: &[u8]) -> Result<()> {
    let options = WriteOptions {
        write_type: Some(WriteType::WithoutResponse),
        ..Default::default()
    };
    session
        .write_characteristic_value_with_options(id, frame, options)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ambiguous_hubs_need_an_explicit_address() {
        let address = "AA:BB:CC:DD:EE:FF";
        assert!(eligible("LEGO DUPLO Train", address, ""));
        assert!(!eligible("LEGO Hub", address, ""));
        assert!(!eligible("DUPLO Train", address, "AA:BB:CC:DD:EE:01"));
        assert!(eligible("", address, "aa:bb:cc:dd:ee:ff"));
    }
}
