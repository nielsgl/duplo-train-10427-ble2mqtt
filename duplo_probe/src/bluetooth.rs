mod pairing;
pub mod remote;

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

async fn find(
    options: &Options,
    command: Command,
    wait_for_absence: bool,
) -> Result<Option<(BluetoothSession, DeviceInfo)>> {
    let nearby = command == Command::PairNearby;
    ensure!(
        !nearby || options.allow_nearby_pairing,
        "Nearby pairing is disabled"
    );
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

    let seconds = if nearby {
        options.scan_seconds.min(10)
    } else {
        options.scan_seconds
    };
    let watch = options
        .auto_connect
        .then_some((options.train_address.as_str(), wait_for_absence));
    let mut devices = scan(&session, &adapter.id, seconds, watch).await?;
    // A remote tap can arrive before the first advertisement after power-on.
    // Extend only short, empty scans. Never repeat a connection or a write.
    if command == Command::Green && devices.is_empty() && options.scan_seconds <= 15 {
        println!("No LEGO advertisement yet. Scanning once more for the remote test.");
        devices = scan(&session, &adapter.id, options.scan_seconds, None).await?;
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
        return Ok(None);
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
    if nearby {
        // A rotating address cannot be pinned across power cycles. Limit this
        // explicit one-shot command to the observed 10427 advertisement.
        ensure!(
            train
                .name
                .as_deref()
                .is_some_and(|s| s.trim() == "DUPLO Train")
                && train.services.contains(&SERVICE)
                && train.manufacturer_data.get(&LEGO).and_then(|v| v.get(1)) == Some(&0x21)
                && matches!(train.rssi, Some(-65..=0)),
            "Nearby pairing requires the DUPLO Train advertisement and RSSI of at least -65 dBm"
        );
    }
    let current = session.get_device_info(id).await?;
    ensure!(
        current.mac_address == train.mac_address,
        "Train address changed after discovery. Retry with the confirmed address."
    );
    ensure!(
        !current.connected,
        "Already connected. Leaving the existing connection alone."
    );
    Ok(Some((session, current)))
}

pub async fn run(options: &Options, command: Command) -> Result<()> {
    let Some((session, current)) = find(options, command, false).await? else {
        return Ok(());
    };
    let nearby = command == Command::PairNearby;
    println!("Connecting to {}", current.mac_address);
    let result = timeout(
        Duration::from_secs(if options.pair || nearby { 85 } else { 45 }),
        exchange(&session, &current, options.pair || nearby, command, false),
    )
    .await;
    release(&session, &current).await;
    result.context("Bluetooth exchange timed out")?
}

async fn release(session: &BluetoothSession, train: &DeviceInfo) {
    let id = &train.id;
    // Connect can time out after the link came up but before service discovery.
    // Always release the selected link, even when notification setup failed.
    match timeout(Duration::from_secs(5), session.disconnect(id)).await {
        Ok(Ok(())) => println!("Released train connection"),
        Ok(Err(e)) => eprintln!("Disconnect: {e}"),
        Err(_) => eprintln!("Disconnect timed out"),
    }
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
    watch: Option<(&str, bool)>,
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
    if watch.is_some() {
        println!("AUTO waiting for the bonded train");
    } else {
        println!("SCAN listening for {seconds}s");
    }
    // Keep a single discovery session open while waiting. A cached bond
    // alone is never evidence that a powered-off train has come back.
    // Look up the bonded BlueZ object once. While the train is off, avoid
    // fetching every nearby device on each scan window.
    let target = if let Some((address, _)) = watch {
        session
            .get_devices_on_adapter(adapter)
            .await?
            .into_iter()
            .find(|d| d.mac_address.to_string().eq_ignore_ascii_case(address))
            .map(|d| d.id)
    } else {
        None
    };
    let mut quiet_windows = 0;
    let mut deferred = watch.is_some_and(|(_, defer)| defer);
    let mut health_check = tokio::time::Instant::now();
    let devices = loop {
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
                    None => bail!("Bluetooth discovery stream closed"),
                },
            }
        }
        if let Some(id) = &target
            && !fresh.contains(id)
            && !deferred
            && health_check.elapsed() < Duration::from_secs(60)
        {
            continue;
        }
        health_check = tokio::time::Instant::now();
        let snapshot = session.get_devices_on_adapter(adapter).await?;
        let devices: Vec<_> = snapshot
            .into_iter()
            .filter(|d| {
                fresh.contains(&d.id)
                    && (d.manufacturer_data.contains_key(&LEGO) || d.services.contains(&SERVICE))
            })
            .collect();
        if let Some((address, _)) = watch {
            let seen = devices
                .iter()
                .find(|d| d.mac_address.to_string().eq_ignore_ascii_case(address));
            if deferred {
                quiet_windows = if seen.is_none() { quiet_windows + 1 } else { 0 };
                if quiet_windows >= 2 {
                    deferred = false;
                }
                continue;
            }
            if !seen.is_some_and(|d| d.paired && d.bonded && !d.connected) {
                continue;
            }
        }
        println!("SCAN fresh={} LEGO={}", fresh.len(), devices.len());
        break devices;
    };
    session
        .stop_discovery_on_adapter(adapter)
        .await
        .context("Cannot release BlueZ discovery session")?;
    Ok(devices)
}

async fn exchange(
    session: &BluetoothSession,
    train: &DeviceInfo,
    pair: bool,
    command: Command,
    keep_notifications: bool,
) -> Result<()> {
    let id = &train.id;
    let nearby = command == Command::PairNearby;
    let mut state = train.clone();
    if pair {
        // Separate link and service discovery errors from a pairing timeout.
        println!("LINK connecting before pairing");
        session
            .connect_with_timeout(id, Duration::from_secs(15))
            .await
            .context("BlueZ connection or service discovery failed before pairing")?;
        state = session.get_device_info(id).await?;
        ensure!(state.connected, "Disconnected before pairing");
        println!(
            "LINK connected paired={} bonded={}",
            state.paired, state.bonded
        );
        session
            .get_service_characteristic_by_uuid(id, SERVICE, CHARACTERISTIC)
            .await
            .context("LEGO characteristic missing before pairing")?;
    }
    if pair && !state.paired {
        println!("PAIR requesting explicit pairing for {}", train.mac_address);
        let pairing = pairing::pair(id, Duration::from_secs(if nearby { 45 } else { 20 })).await;
        if let Ok(status) = session.get_device_info(id).await {
            println!(
                "PAIR paired={} bonded={} connected={}",
                status.paired, status.bonded, status.connected
            );
            state = status;
        }
        pairing.context("BlueZ pairing failed")?;
        ensure!(state.paired, "Pairing not confirmed by BlueZ");
    }
    if !state.connected {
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
    if (!keep_notifications || result.is_err())
        && let Err(e) = session.stop_notify(&ch.id).await
    {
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
